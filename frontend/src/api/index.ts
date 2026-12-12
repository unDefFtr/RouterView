// Auth owns advancement; transport captures this opaque lifetime before awaiting.
// This is not a credential or a second copy of authenticated user state.
let authenticationGeneration = 0;

export function getAuthenticationGeneration(): number {
  return authenticationGeneration;
}

export function advanceAuthenticationGeneration(): number {
  authenticationGeneration += 1;
  return authenticationGeneration;
}

interface AuthCookieOperationOptions {
  /** False only for logout, whose server-side revocation must never be skipped. */
  skipWhenSuperseded?: boolean;
}

let authCookieQueue: Promise<void> = Promise.resolve();
let authCookieIntent = 0;

function supersededAuthOperation(): DOMException {
  return new DOMException('Authentication operation superseded', 'AbortError');
}

/**
 * Serializes every authentication request that can write the session or CSRF
 * cookie. The browser applies Set-Cookie while response headers settle, which
 * precedes the JavaScript continuation, so request settlement is the only
 * ordering boundary that can protect a newer session from an older response.
 *
 * A queued operation is skipped before dispatch when a later authentication
 * lifecycle or cookie-writing intent superseded it. A dispatched request is
 * never released by a local timer: the barrier advances when fetch settles,
 * and an aborted fetch can no longer apply Set-Cookie. Logout always runs so
 * its server-side revocation is not lost. OIDC completion is a full-document
 * navigation whose cookie is written before this document's queue exists.
 */
function runAuthCookieOperation<T>(
  operation: () => Promise<T>,
  options: AuthCookieOperationOptions = {},
): Promise<T> {
  const generation = getAuthenticationGeneration();
  const intent = ++authCookieIntent;
  const settled = authCookieQueue.then(() => {
    if (
      options.skipWhenSuperseded !== false
      && (
        generation !== getAuthenticationGeneration()
        || intent !== authCookieIntent
      )
    ) {
      throw supersededAuthOperation();
    }
    return operation();
  });
  authCookieQueue = settled.then(() => undefined, () => undefined);
  return settled;
}

const API_BASE = '/api';
const DEFAULT_TIMEOUT_MS = 15_000;
const CSRF_COOKIE = '__Host-routerview_csrf';

export const API_UNAUTHORIZED_EVENT = 'routerview:unauthorized';

type JsonRecord = Record<string, unknown>;
type Parser<T> = (value: unknown, path: string) => T;

export interface ApiErrorDetail {
  code: string;
  message: string;
  fields: Record<string, unknown>;
  request_id: string;
}

export class ApiError extends Error {
  readonly status: number;
  readonly detail: ApiErrorDetail;

  constructor(status: number, detail: ApiErrorDetail) {
    super(detail.message);
    this.name = 'ApiError';
    this.status = status;
    this.detail = detail;
  }
}

export class ApiSchemaError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'ApiSchemaError';
  }
}

interface ApiRequestOptions extends Omit<RequestInit, 'body'> {
  body?: unknown;
  timeoutMs?: number;
  invalidateSessionOnUnauthorized?: boolean;
}

function schemaError(path: string, expected: string): never {
  throw new ApiSchemaError(`Invalid API response at ${path}: expected ${expected}`);
}

function asRecord(value: unknown, path = 'response'): JsonRecord {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    return schemaError(path, 'object');
  }
  return value as JsonRecord;
}

function asString(value: unknown, path: string): string {
  return typeof value === 'string' ? value : schemaError(path, 'string');
}

function asBoolean(value: unknown, path: string): boolean {
  return typeof value === 'boolean' ? value : schemaError(path, 'boolean');
}

function asNumber(value: unknown, path: string): number {
  return typeof value === 'number' && Number.isFinite(value)
    ? value
    : schemaError(path, 'finite number');
}

function asInteger(value: unknown, path: string): number {
  const number = asNumber(value, path);
  return Number.isSafeInteger(number) ? number : schemaError(path, 'safe integer');
}

function asNullableString(value: unknown, path: string): string | null {
  return value === null ? null : asString(value, path);
}

function optional<T>(
  record: JsonRecord,
  key: string,
  parser: (value: unknown, path: string) => T,
): T | undefined {
  return record[key] === undefined ? undefined : parser(record[key], `response.${key}`);
}

function arrayOf<T>(value: unknown, path: string, parser: Parser<T>): T[] {
  if (!Array.isArray(value)) return schemaError(path, 'array');
  return value.map((item, index) => parser(item, `${path}[${index}]`));
}

function parseErrorDetail(value: unknown): ApiErrorDetail | null {
  try {
    const envelope = asRecord(value);
    const error = asRecord(envelope.error, 'response.error');
    const fields = error.fields === undefined
      ? {}
      : asRecord(error.fields, 'response.error.fields');
    return {
      code: asString(error.code, 'response.error.code'),
      message: asString(error.message, 'response.error.message'),
      fields,
      request_id: asString(error.request_id, 'response.error.request_id'),
    };
  } catch {
    return null;
  }
}

function csrfTokenFromCookie(): string | null {
  if (typeof document === 'undefined') return null;
  for (const rawPart of document.cookie.split(';')) {
    const part = rawPart.trimStart();
    const separator = part.indexOf('=');
    if (separator < 0 || part.slice(0, separator) !== CSRF_COOKIE) continue;
    return part.slice(separator + 1);
  }
  return null;
}

function isMutation(method: string): boolean {
  return !['GET', 'HEAD', 'OPTIONS'].includes(method);
}

function emitUnauthorized(detail: ApiErrorDetail, generation: number): void {
  if (generation !== authenticationGeneration || typeof window === 'undefined') return;
  window.dispatchEvent(new CustomEvent(API_UNAUTHORIZED_EVENT, { detail: { ...detail, generation } }));
}

async function apiRequest<T>(
  path: string,
  parser: Parser<T>,
  options: ApiRequestOptions = {},
): Promise<T> {
  const authenticationGenerationAtStart = getAuthenticationGeneration();
  const {
    body,
    timeoutMs = DEFAULT_TIMEOUT_MS,
    invalidateSessionOnUnauthorized = true,
    signal: callerSignal,
    headers: initialHeaders,
    ...fetchOptions
  } = options;
  const method = (fetchOptions.method ?? 'GET').toUpperCase();
  const headers = new Headers(initialHeaders);
  const csrf = isMutation(method) ? csrfTokenFromCookie() : null;
  if (csrf !== null && !headers.has('X-CSRF-Token')) {
    headers.set('X-CSRF-Token', csrf);
  }
  if (body !== undefined && !headers.has('Content-Type')) {
    headers.set('Content-Type', 'application/json');
  }

  const controller = new AbortController();
  const abortFromCaller = () => controller.abort(callerSignal?.reason);
  if (callerSignal?.aborted) abortFromCaller();
  else callerSignal?.addEventListener('abort', abortFromCaller, { once: true });
  const timeout = setTimeout(() => {
    controller.abort(new DOMException('API request timed out', 'TimeoutError'));
  }, timeoutMs);

  let response: Response;
  let text: string;
  try {
    response = await fetch(`${API_BASE}${path}`, {
      ...fetchOptions,
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
      credentials: 'same-origin',
      signal: controller.signal,
    });

    text = response.status === 204 ? '' : await response.text();
  } catch (cause) {
    // Body readers can report AbortError even when our deadline fired.
    // The linked signal retains the first abort reason across both awaits.
    controller.signal.throwIfAborted();
    if (typeof cause === 'object' && cause !== null && 'name' in cause && cause.name === 'AbortError') {
      throw new TypeError('API connection interrupted', { cause });
    }
    throw cause;
  } finally {
    clearTimeout(timeout);
    callerSignal?.removeEventListener('abort', abortFromCaller);
  }

  let payload: unknown;
  if (text.length > 0) {
    try {
      payload = JSON.parse(text) as unknown;
    } catch {
      if (response.ok) throw new ApiSchemaError('API response is not valid JSON');
    }
  }

  if (!response.ok) {
    const detail = parseErrorDetail(payload) ?? {
      code: 'http_error',
      message: `Request failed with HTTP ${response.status}`,
      fields: {},
      request_id: '',
    };
    if (response.status === 401 && invalidateSessionOnUnauthorized) {
      emitUnauthorized(detail, authenticationGenerationAtStart);
    }
    throw new ApiError(response.status, detail);
  }

  return parser(payload, 'response');
}

function parseVoid(value: unknown): void {
  if (value !== undefined) schemaError('response', 'empty response');
}

export interface HealthResponse {
  status: 'ok';
  version: string;
}

function parseHealth(value: unknown): HealthResponse {
  const record = asRecord(value);
  const status = asString(record.status, 'response.status');
  if (status !== 'ok') schemaError('response.status', '"ok"');
  return { status, version: asString(record.version, 'response.version') };
}

export async function fetchHealth(): Promise<HealthResponse> {
  return apiRequest('/health', parseHealth);
}

// Authentication

export type UserRole = 'admin' | 'viewer';
export type Capability = 'read' | 'configure' | 'manage_devices' | 'manage_sessions';
export type AuthMethod = 'password' | 'oidc' | 'pairing';

export interface OidcStatus {
  provider_name: string;
  available: boolean;
}

export interface AuthStatus {
  setup_required: boolean;
  authenticated: boolean;
  oidc: OidcStatus | null;
}

export interface AuthUser {
  username: string;
  display_name: string;
  role: UserRole;
  session_kind: string;
  auth_method: AuthMethod;
  provider_name: string | null;
  capabilities: Capability[];
}

export interface AuthSession {
  id: string;
  username: string;
  display_name: string;
  role: UserRole;
  session_kind: string;
  auth_method: AuthMethod;
  provider_name: string | null;
  label: string | null;
  created_at: number;
  last_seen_at: number;
  expires_at: number;
  active: boolean;
}

export interface PairingResult {
  code: string;
  expires_at: number;
  role: UserRole;
  label: string;
}

function parseRole(value: unknown, path: string): UserRole {
  const role = asString(value, path);
  return role === 'admin' || role === 'viewer'
    ? role
    : schemaError(path, 'admin or viewer');
}

function parseCapability(value: unknown, path: string): Capability {
  const capability = asString(value, path);
  return ['read', 'configure', 'manage_devices', 'manage_sessions'].includes(capability)
    ? capability as Capability
    : schemaError(path, 'known capability');
}

function parseAuthMethod(value: unknown, path: string): AuthMethod {
  const authMethod = asString(value, path);
  return ['password', 'oidc', 'pairing'].includes(authMethod)
    ? authMethod as AuthMethod
    : schemaError(path, 'password, oidc, or pairing');
}

function parseOidcStatus(value: unknown, path: string): OidcStatus | null {
  if (value === null) return null;
  const record = asRecord(value, path);
  return {
    provider_name: asString(record.provider_name, `${path}.provider_name`),
    available: asBoolean(record.available, `${path}.available`),
  };
}

function parseAuthStatus(value: unknown): AuthStatus {
  const record = asRecord(value);
  return {
    setup_required: asBoolean(record.setup_required, 'response.setup_required'),
    authenticated: asBoolean(record.authenticated, 'response.authenticated'),
    oidc: parseOidcStatus(record.oidc, 'response.oidc'),
  };
}

function parseAuthUser(value: unknown): AuthUser {
  const record = asRecord(value);
  return {
    username: asString(record.username, 'response.username'),
    display_name: asString(record.display_name, 'response.display_name'),
    role: parseRole(record.role, 'response.role'),
    session_kind: asString(record.session_kind, 'response.session_kind'),
    auth_method: parseAuthMethod(record.auth_method, 'response.auth_method'),
    provider_name: asNullableString(record.provider_name, 'response.provider_name'),
    capabilities: arrayOf(record.capabilities, 'response.capabilities', parseCapability),
  };
}

function parseSession(value: unknown, path = 'response'): AuthSession {
  const record = asRecord(value, path);
  return {
    id: asString(record.id, `${path}.id`),
    username: asString(record.username, `${path}.username`),
    display_name: asString(record.display_name, `${path}.display_name`),
    role: parseRole(record.role, `${path}.role`),
    session_kind: asString(record.session_kind, `${path}.session_kind`),
    auth_method: parseAuthMethod(record.auth_method, `${path}.auth_method`),
    provider_name: asNullableString(record.provider_name, `${path}.provider_name`),
    label: asNullableString(record.label, `${path}.label`),
    created_at: asInteger(record.created_at, `${path}.created_at`),
    last_seen_at: asInteger(record.last_seen_at, `${path}.last_seen_at`),
    expires_at: asInteger(record.expires_at, `${path}.expires_at`),
    active: asBoolean(record.active, `${path}.active`),
  };
}

function parseSessions(value: unknown): AuthSession[] {
  const record = asRecord(value);
  return arrayOf(record.sessions, 'response.sessions', parseSession);
}

function parsePairing(value: unknown): PairingResult {
  const record = asRecord(value);
  return {
    code: asString(record.code, 'response.code'),
    expires_at: asInteger(record.expires_at, 'response.expires_at'),
    role: parseRole(record.role, 'response.role'),
    label: asString(record.label, 'response.label'),
  };
}

export async function fetchAuthStatus(): Promise<AuthStatus> {
  return apiRequest('/auth/status', parseAuthStatus);
}

export async function fetchMe(): Promise<AuthUser> {
  return apiRequest('/auth/me', parseAuthUser);
}

export async function login(username: string, password: string): Promise<AuthUser> {
  return runAuthCookieOperation(() => apiRequest('/auth/login', parseAuthUser, {
    method: 'POST',
    body: { username, password },
    invalidateSessionOnUnauthorized: false,
  }));
}

export async function setupAdmin(
  token: string,
  username: string,
  password: string,
): Promise<AuthUser> {
  return runAuthCookieOperation(() => apiRequest('/auth/setup', parseAuthUser, {
    method: 'POST',
    body: { token, username, password },
    invalidateSessionOnUnauthorized: false,
  }));
}

export async function logout(): Promise<void> {
  return runAuthCookieOperation(
    () => apiRequest('/auth/logout', parseVoid, {
      method: 'POST',
      invalidateSessionOnUnauthorized: false,
    }),
    { skipWhenSuperseded: false },
  );
}

export async function pair(code: string): Promise<AuthUser> {
  return runAuthCookieOperation(() => apiRequest('/auth/pair', parseAuthUser, {
    method: 'POST',
    body: { code },
    invalidateSessionOnUnauthorized: false,
  }));
}

export async function createPairing(
  label: string,
  role: UserRole,
  password?: string,
): Promise<PairingResult> {
  const requestGeneration = getAuthenticationGeneration();
  try {
    return await apiRequest('/auth/pairings', parsePairing, {
      method: 'POST',
      body: { label, role, ...(password === undefined ? {} : { password }) },
      invalidateSessionOnUnauthorized: false,
    });
  } catch (error) {
    if (!(error instanceof ApiError) || error.status !== 401) throw error;
    if (requestGeneration !== getAuthenticationGeneration()) throw error;
    let sessionStillValid = false;
    try {
      const status = await apiRequest('/auth/status', parseAuthStatus, {
        invalidateSessionOnUnauthorized: false,
      });
      sessionStillValid = status.authenticated;
    } catch {
      // A session that cannot be verified must not remain trusted locally.
    }
    if (!sessionStillValid && requestGeneration === getAuthenticationGeneration()) {
      emitUnauthorized(error.detail, requestGeneration);
    }
    throw error;
  }
}
export async function fetchSessions(): Promise<AuthSession[]> {
  return apiRequest('/auth/sessions', parseSessions);
}

export async function revokeSession(id: string): Promise<void> {
  return apiRequest(`/auth/sessions/${encodeURIComponent(id)}`, parseVoid, {
    method: 'DELETE',
  });
}

// Traffic history

export interface TrafficRouterMetadata {
  id: string;
  hardware_identity: string | null;
  fallback_target: string;
  identity_source: string;
  first_seen_at_ms: number;
  last_seen_at_ms: number;
  lifecycle: 'managed' | 'deleted' | 'history_only';
  deleted_at_ms: number | null;
}

export interface TrafficInterfaceMetadata {
  id: string;
  name: string;
  kind: string;
  hardware_id: string | null;
  aggregate: boolean;
  first_seen_at_ms: number;
  last_seen_at_ms: number;
}
export interface TrafficRouterSource {
  router: TrafficRouterMetadata;
  wan_interfaces: TrafficInterfaceMetadata[];
}

export interface TrafficRouterSourcesResponse {
  current_router_id: string | null;
  routers: TrafficRouterSource[];
}


export interface TrafficCoverage {
  requested_duration_ms: number;
  exact_duration_ms: number;
  estimated_duration_ms: number;
  covered_duration_ms: number;
  completeness: number;
  gap_count: number;
}

export interface TrafficHistoryPoint {
  timestamp_ms: number;
  download_bps: number;
  upload_bps: number;
  wan_name?: string | null;
  started_at_ms?: number;
  ended_at_ms?: number;
  duration_ms?: number;
  download_bytes?: string;
  upload_bytes?: string;
  exact_download_bytes?: string;
  exact_upload_bytes?: string;
  estimated_download_bytes?: string;
  estimated_upload_bytes?: string;
  exact_duration_ms?: number;
  estimated_duration_ms?: number;
  sample_count?: number;
  estimated?: boolean;
  complete?: boolean;
}

export interface TrafficHistoryTotals {
  download_bytes?: number | string;
  upload_bytes?: number | string;
  total_download_bytes?: string;
  total_upload_bytes?: string;
  exact_download_bytes?: string;
  exact_upload_bytes?: string;
  estimated_download_bytes?: string;
  estimated_upload_bytes?: string;
  estimated?: boolean;
  complete?: boolean;
  coverage_ratio?: number;
}

export interface TrafficHistoryResponse {
  schema_version?: 4;
  router?: TrafficRouterMetadata;
  interface?: TrafficInterfaceMetadata;
  wan_interfaces?: TrafficInterfaceMetadata[];
  points: TrafficHistoryPoint[];
  interval_secs?: number;
  bucket_size_ms?: number;
  wan_names?: string[];
  totals?: TrafficHistoryTotals;
  coverage?: TrafficCoverage;
}

export type TrafficHistorySelector =
  | { routerId: string; interfaceId: string; wanName?: never }
  | { routerId: string; wanName: string; interfaceId?: never }
  | { routerId: string; interfaceId?: never; wanName?: never };

function asDecimalString(value: unknown, path: string): string {
  const string = asString(value, path);
  return /^\d+$/.test(string) ? string : schemaError(path, 'unsigned decimal string');
}

function parseTrafficRouter(value: unknown, path: string): TrafficRouterMetadata {
  const record = asRecord(value, path);
  const lifecycle = asString(record.lifecycle, `${path}.lifecycle`);
  if (!['managed', 'deleted', 'history_only'].includes(lifecycle)) {
    return schemaError(`${path}.lifecycle`, 'known lifecycle');
  }
  return {
    id: asString(record.id, `${path}.id`),
    hardware_identity: asNullableString(record.hardware_identity, `${path}.hardware_identity`),
    fallback_target: asString(record.fallback_target, `${path}.fallback_target`),
    identity_source: asString(record.identity_source, `${path}.identity_source`),
    first_seen_at_ms: asInteger(record.first_seen_at_ms, `${path}.first_seen_at_ms`),
    last_seen_at_ms: asInteger(record.last_seen_at_ms, `${path}.last_seen_at_ms`),
    lifecycle: lifecycle as TrafficRouterMetadata['lifecycle'],
    deleted_at_ms: record.deleted_at_ms === null
      ? null
      : asInteger(record.deleted_at_ms, `${path}.deleted_at_ms`),
  };
}

function parseTrafficInterface(value: unknown, path: string): TrafficInterfaceMetadata {
  const record = asRecord(value, path);
  return {
    id: asString(record.id, `${path}.id`),
    name: asString(record.name, `${path}.name`),
    kind: asString(record.kind, `${path}.kind`),
    hardware_id: asNullableString(record.hardware_id, `${path}.hardware_id`),
    aggregate: asBoolean(record.aggregate, `${path}.aggregate`),
    first_seen_at_ms: asInteger(record.first_seen_at_ms, `${path}.first_seen_at_ms`),
    last_seen_at_ms: asInteger(record.last_seen_at_ms, `${path}.last_seen_at_ms`),
  };
}
function parseTrafficRouterSource(value: unknown, path: string): TrafficRouterSource {
  const record = asRecord(value, path);
  return {
    router: parseTrafficRouter(record.router, `${path}.router`),
    wan_interfaces: arrayOf(
      record.wan_interfaces,
      `${path}.wan_interfaces`,
      parseTrafficInterface,
    ),
  };
}

function parseTrafficRouterSources(value: unknown): TrafficRouterSourcesResponse {
  const record = asRecord(value);
  return {
    current_router_id: asNullableString(record.current_router_id, 'response.current_router_id'),
    routers: arrayOf(record.routers, 'response.routers', parseTrafficRouterSource),
  };
}

export async function fetchTrafficRouters(signal?: AbortSignal): Promise<TrafficRouterSourcesResponse> {
  return apiRequest('/traffic/routers', parseTrafficRouterSources, { signal });
}


function parseTrafficCoverage(value: unknown, path: string): TrafficCoverage {
  const record = asRecord(value, path);
  return {
    requested_duration_ms: asInteger(record.requested_duration_ms, `${path}.requested_duration_ms`),
    exact_duration_ms: asInteger(record.exact_duration_ms, `${path}.exact_duration_ms`),
    estimated_duration_ms: asInteger(
      record.estimated_duration_ms,
      `${path}.estimated_duration_ms`,
    ),
    covered_duration_ms: asInteger(record.covered_duration_ms, `${path}.covered_duration_ms`),
    completeness: asNumber(record.completeness, `${path}.completeness`),
    gap_count: asInteger(record.gap_count, `${path}.gap_count`),
  };
}

function parseTrafficPoint(
  value: unknown,
  path = 'response',
  canonical = false,
): TrafficHistoryPoint {
  const record = asRecord(value, path);
  const integer = (key: string) => canonical
    ? asInteger(record[key], `${path}.${key}`)
    : record[key] === undefined ? undefined : asInteger(record[key], `${path}.${key}`);
  const decimal = (key: string) => canonical
    ? asDecimalString(record[key], `${path}.${key}`)
    : record[key] === undefined ? undefined : asDecimalString(record[key], `${path}.${key}`);
  return {
    timestamp_ms: asInteger(record.timestamp_ms, `${path}.timestamp_ms`),
    download_bps: asNumber(record.download_bps, `${path}.download_bps`),
    upload_bps: asNumber(record.upload_bps, `${path}.upload_bps`),
    wan_name: record.wan_name === undefined
      ? undefined
      : asNullableString(record.wan_name, `${path}.wan_name`),
    started_at_ms: integer('started_at_ms'),
    ended_at_ms: integer('ended_at_ms'),
    duration_ms: integer('duration_ms'),
    download_bytes: decimal('download_bytes'),
    upload_bytes: decimal('upload_bytes'),
    exact_download_bytes: decimal('exact_download_bytes'),
    exact_upload_bytes: decimal('exact_upload_bytes'),
    estimated_download_bytes: decimal('estimated_download_bytes'),
    estimated_upload_bytes: decimal('estimated_upload_bytes'),
    exact_duration_ms: integer('exact_duration_ms'),
    estimated_duration_ms: integer('estimated_duration_ms'),
    sample_count: integer('sample_count'),
    estimated: canonical
      ? asBoolean(record.estimated, `${path}.estimated`)
      : record.estimated === undefined
        ? undefined
        : asBoolean(record.estimated, `${path}.estimated`),
    complete: canonical
      ? asBoolean(record.complete, `${path}.complete`)
      : record.complete === undefined
        ? undefined
        : asBoolean(record.complete, `${path}.complete`),
  };
}

function parseTrafficTotals(
  value: unknown,
  path = 'response.totals',
  canonical = false,
): TrafficHistoryTotals {
  const record = asRecord(value, path);
  const decimal = (key: string) => record[key] === undefined
    ? undefined
    : asDecimalString(record[key], `${path}.${key}`);
  const requiredDecimal = (key: string) => asDecimalString(record[key], `${path}.${key}`);
  const legacyBytes = (key: string): number | string | undefined => {
    const candidate = record[key];
    if (candidate === undefined) return undefined;
    if (typeof candidate === 'number') return asNumber(candidate, `${path}.${key}`);
    return asDecimalString(candidate, `${path}.${key}`);
  };
  return {
    download_bytes: canonical ? requiredDecimal('download_bytes') : legacyBytes('download_bytes'),
    upload_bytes: canonical ? requiredDecimal('upload_bytes') : legacyBytes('upload_bytes'),
    total_download_bytes: decimal('total_download_bytes'),
    total_upload_bytes: decimal('total_upload_bytes'),
    exact_download_bytes: canonical
      ? requiredDecimal('exact_download_bytes')
      : decimal('exact_download_bytes'),
    exact_upload_bytes: canonical
      ? requiredDecimal('exact_upload_bytes')
      : decimal('exact_upload_bytes'),
    estimated_download_bytes: canonical
      ? requiredDecimal('estimated_download_bytes')
      : decimal('estimated_download_bytes'),
    estimated_upload_bytes: canonical
      ? requiredDecimal('estimated_upload_bytes')
      : decimal('estimated_upload_bytes'),
    estimated: canonical
      ? asBoolean(record.estimated, `${path}.estimated`)
      : optional(record, 'estimated', asBoolean),
    complete: canonical
      ? asBoolean(record.complete, `${path}.complete`)
      : optional(record, 'complete', asBoolean),
    coverage_ratio: canonical
      ? asNumber(record.coverage_ratio, `${path}.coverage_ratio`)
      : optional(record, 'coverage_ratio', asNumber),
  };
}

function parseTrafficHistory(value: unknown): TrafficHistoryResponse {
  const record = asRecord(value);
  const rawSchemaVersion = record.schema_version;
  const schemaVersion = rawSchemaVersion === undefined
    ? undefined
    : asInteger(rawSchemaVersion, 'response.schema_version');
  if (schemaVersion !== undefined && schemaVersion !== 4) {
    schemaError('response.schema_version', '4');
  }
  const canonical = schemaVersion === 4;
  return {
    schema_version: canonical ? 4 : undefined,
    router: canonical
      ? parseTrafficRouter(record.router, 'response.router')
      : record.router === undefined ? undefined : parseTrafficRouter(record.router, 'response.router'),
    interface: canonical
      ? parseTrafficInterface(record.interface, 'response.interface')
      : record.interface === undefined
        ? undefined
        : parseTrafficInterface(record.interface, 'response.interface'),
    wan_interfaces: canonical
      ? arrayOf(record.wan_interfaces, 'response.wan_interfaces', parseTrafficInterface)
      : record.wan_interfaces === undefined
        ? undefined
        : arrayOf(record.wan_interfaces, 'response.wan_interfaces', parseTrafficInterface),
    points: arrayOf(
      record.points,
      'response.points',
      (point, path) => parseTrafficPoint(point, path, canonical),
    ),
    interval_secs: canonical
      ? asInteger(record.interval_secs, 'response.interval_secs')
      : optional(record, 'interval_secs', asInteger),
    bucket_size_ms: canonical
      ? asInteger(record.bucket_size_ms, 'response.bucket_size_ms')
      : optional(record, 'bucket_size_ms', asInteger),
    wan_names: record.wan_names === undefined
      ? undefined
      : arrayOf(record.wan_names, 'response.wan_names', asString),
    totals: canonical
      ? parseTrafficTotals(record.totals, 'response.totals', true)
      : record.totals === undefined ? undefined : parseTrafficTotals(record.totals),
    coverage: canonical
      ? parseTrafficCoverage(record.coverage, 'response.coverage')
      : record.coverage === undefined
        ? undefined
        : parseTrafficCoverage(record.coverage, 'response.coverage'),
  };
}

export async function fetchTrafficHistory(
  start: number,
  end: number,
  selector: TrafficHistorySelector,
  signal?: AbortSignal,
  maxPoints?: number,
): Promise<TrafficHistoryResponse> {
  const query = new URLSearchParams({
    start: String(start),
    end: String(end),
    router_id: selector.routerId,
  });
  if (selector.interfaceId) query.set('interface_id', selector.interfaceId);
  if (selector.wanName) query.set('wan_name', selector.wanName);
  if (maxPoints !== undefined) query.set('max_points', String(maxPoints));
  return apiRequest(`/traffic?${query.toString()}`, parseTrafficHistory, { signal });
}

// Device overrides and OUI

export interface DeviceOverride {
  mac: string;
  custom_name: string | null;
  custom_type: string | null;
  updated_at: number;
}

export interface UpdateOverrideRequest {
  custom_name?: string | null;
  custom_type?: string | null;
}

function parseDeviceOverride(value: unknown, path = 'response'): DeviceOverride {
  const record = asRecord(value, path);
  return {
    mac: asString(record.mac, `${path}.mac`),
    custom_name: asNullableString(record.custom_name, `${path}.custom_name`),
    custom_type: asNullableString(record.custom_type, `${path}.custom_type`),
    updated_at: asInteger(record.updated_at, `${path}.updated_at`),
  };
}

function parseDeviceOverrides(value: unknown): DeviceOverride[] {
  return arrayOf(value, 'response', parseDeviceOverride);
}

export async function fetchDeviceOverrides(
  deviceId: string,
  signal?: AbortSignal,
): Promise<DeviceOverride[]> {
  const query = new URLSearchParams({ device_id: deviceId });
  return apiRequest(`/devices?${query.toString()}`, parseDeviceOverrides, { signal });
}

export async function updateDeviceOverride(
  deviceId: string,
  mac: string,
  data: UpdateOverrideRequest,
  signal?: AbortSignal,
): Promise<DeviceOverride[]> {
  const query = new URLSearchParams({ device_id: deviceId });
  return apiRequest(
    `/devices/${encodeURIComponent(mac)}?${query.toString()}`,
    parseDeviceOverrides,
    {
      method: 'PUT',
      body: data,
      signal,
    },
  );
}

export interface OuiEntry {
  mac: string;
  vendor: string | null;
}

function parseOuiEntries(value: unknown): OuiEntry[] {
  const record = asRecord(value);
  return arrayOf(record.entries, 'response.entries', (item, path = 'response.entries') => {
    const entry = asRecord(item, path);
    return {
      mac: asString(entry.mac, `${path}.mac`),
      vendor: entry.vendor === undefined
        ? null
        : asNullableString(entry.vendor, `${path}.vendor`),
    };
  });
}

export async function fetchOuiEntries(macs: string[]): Promise<OuiEntry[]> {
  const query = macs.map(encodeURIComponent).join(',');
  return apiRequest(`/oui/lookup?macs=${query}`, parseOuiEntries);
}

// Configuration

export interface ServiceConfig {
  revision: number;
  probe_interval_secs: number;
  db_raw_retention_days: number;
  db_total_retention_days: number;
  latency_good_ms: number;
  latency_poor_ms: number;
  theme: string;
  allow_insecure_router_http: boolean;
}

export interface ConfigUpdateResult {
  saved: string[];
  requires_restart: string[];
  revision: number;
}

export interface DeviceConnectionDraft {
  router_type?: 'routeros';
  router_host: string;
  router_port: number;
  router_scheme: 'http' | 'https';
  router_username: string;
  router_password: string;
  accept_invalid_certs: boolean;
}

export interface RegisterManagedDeviceRequest extends DeviceConnectionDraft {
  poll_interval_secs: number;
  display_name?: string | null;
  /**
   * Explicit owning workspace. Omitted (or null) keeps the backend's implicit
   * resolution; an explicit id is sent unchanged and never falls back.
   */
  workspace_id?: string | null;
}

export interface ManagedDeviceConfigPatch {
  router_type?: 'routeros';
  router_host?: string;
  router_port?: number;
  router_scheme?: 'http' | 'https';
  router_username?: string;
  router_password?: string;
  password_mode?: 'keep' | 'replace' | 'clear';
  accept_invalid_certs?: boolean;
  poll_interval_secs?: number;
  display_name?: string | null;
  wizard_completed?: boolean;
  onboarding_state?: 'pending' | 'complete';
}

export interface ConnectionTestResult {
  success: boolean;
  model?: string;
  version?: string;
  error?: string;
}

export type ManagedDeviceLifecycle = 'managed' | 'deleted' | 'history_only';
export type ManagedReadinessState = 'starting' | 'ready' | 'degraded' | 'stopped';

export interface ManagedDeviceReadiness {
  state: ManagedReadinessState;
  reason: string;
  fresh: boolean;
  router_connected: boolean;
  consecutive_failures: number;
  last_successful_poll: string | null;
  stale_after_secs: number;
  last_error: string | null;
}

export interface ManagedDeviceSummary {
  device_id: string;
  display_name: string | null;
  lifecycle: ManagedDeviceLifecycle;
  hardware_identity: string | null;
  configured: boolean;
  onboarding_complete: boolean;
  config_revision: number | null;
  poll_interval_secs: number | null;
  deleted_at_ms: number | null;
  /** Owning workspace membership. A tombstoned device has none. */
  workspace_id: string | null;
  /** Managed asset id; null until the v10 asset schema exists. */
  asset_id: string | null;
  readiness: ManagedDeviceReadiness | null;
}

export interface ManagedDeviceConfigView {
  device_id: string;
  display_name: string | null;
  revision: number;
  router_type: 'routeros';
  router_host: string;
  router_port: number;
  router_scheme: 'http' | 'https';
  router_username: string;
  password_set: boolean;
  accept_invalid_certs: boolean;
  poll_interval_secs: number;
  onboarding_state: 'pending' | 'complete';
  wizard_completed: boolean;
  allow_insecure_router_http: boolean;
}

function parseScheme(value: unknown, path: string): 'http' | 'https' {
  const scheme = asString(value, path);
  return scheme === 'http' || scheme === 'https'
    ? scheme
    : schemaError(path, 'http or https');
}

function parseServiceConfig(value: unknown): ServiceConfig {
  const record = asRecord(value);
  const theme = asString(record.theme, 'response.theme');
  if (!['system', 'light', 'dark'].includes(theme)) schemaError('response.theme', 'known theme');
  return {
    revision: asInteger(record.revision, 'response.revision'),
    probe_interval_secs: asInteger(record.probe_interval_secs, 'response.probe_interval_secs'),
    db_raw_retention_days: asInteger(record.db_raw_retention_days, 'response.db_raw_retention_days'),
    db_total_retention_days: asInteger(record.db_total_retention_days, 'response.db_total_retention_days'),
    latency_good_ms: asInteger(record.latency_good_ms, 'response.latency_good_ms'),
    latency_poor_ms: asInteger(record.latency_poor_ms, 'response.latency_poor_ms'),
    theme,
    allow_insecure_router_http: asBoolean(
      record.allow_insecure_router_http,
      'response.allow_insecure_router_http',
    ),
  };
}

function parseConfigUpdate(value: unknown): ConfigUpdateResult {
  const record = asRecord(value);
  return {
    saved: arrayOf(record.saved, 'response.saved', asString),
    requires_restart: arrayOf(record.requires_restart, 'response.requires_restart', asString),
    revision: asInteger(record.revision, 'response.revision'),
  };
}

function parseConnectionTest(value: unknown): ConnectionTestResult {
  const record = asRecord(value);
  return {
    success: asBoolean(record.success, 'response.success'),
    model: optional(record, 'model', asString),
    version: optional(record, 'version', asString),
    error: optional(record, 'error', asString),
  };
}

function parseManagedReadiness(
  value: unknown,
  path = 'response.readiness',
): ManagedDeviceReadiness | null {
  if (value === null) return null;
  const record = asRecord(value, path);
  const readinessState = asString(record.state, `${path}.state`);
  if (!['starting', 'ready', 'degraded', 'stopped'].includes(readinessState)) {
    return schemaError(`${path}.state`, 'known readiness state');
  }
  return {
    state: readinessState as ManagedReadinessState,
    reason: asString(record.reason, `${path}.reason`),
    fresh: asBoolean(record.fresh, `${path}.fresh`),
    router_connected: asBoolean(record.router_connected, `${path}.router_connected`),
    consecutive_failures: asInteger(record.consecutive_failures, `${path}.consecutive_failures`),
    last_successful_poll: asNullableString(
      record.last_successful_poll,
      `${path}.last_successful_poll`,
    ),
    stale_after_secs: asInteger(record.stale_after_secs, `${path}.stale_after_secs`),
    last_error: asNullableString(record.last_error, `${path}.last_error`),
  };
}

function parseManagedDeviceSummary(value: unknown, path = 'response'): ManagedDeviceSummary {
  const record = asRecord(value, path);
  const lifecycle = asString(record.lifecycle, `${path}.lifecycle`);
  if (!['managed', 'deleted', 'history_only'].includes(lifecycle)) {
    return schemaError(`${path}.lifecycle`, 'known lifecycle');
  }
  return {
    device_id: asString(record.device_id, `${path}.device_id`),
    display_name: asNullableString(record.display_name, `${path}.display_name`),
    lifecycle: lifecycle as ManagedDeviceLifecycle,
    hardware_identity: asNullableString(record.hardware_identity, `${path}.hardware_identity`),
    configured: asBoolean(record.configured, `${path}.configured`),
    onboarding_complete: asBoolean(record.onboarding_complete, `${path}.onboarding_complete`),
    config_revision: record.config_revision === null
      ? null
      : asInteger(record.config_revision, `${path}.config_revision`),
    poll_interval_secs: record.poll_interval_secs === null
      ? null
      : asInteger(record.poll_interval_secs, `${path}.poll_interval_secs`),
    deleted_at_ms: record.deleted_at_ms === null
      ? null
      : asInteger(record.deleted_at_ms, `${path}.deleted_at_ms`),
    workspace_id: asNullableString(record.workspace_id, `${path}.workspace_id`),
    asset_id: asNullableString(record.asset_id, `${path}.asset_id`),
    readiness: record.readiness === undefined
      ? null
      : parseManagedReadiness(record.readiness, `${path}.readiness`),
  };
}

function parseManagedDeviceConfig(value: unknown): ManagedDeviceConfigView {
  const record = asRecord(value);
  const routerType = asString(record.router_type, 'response.router_type');
  if (routerType !== 'routeros') schemaError('response.router_type', 'routeros');
  const onboardingState = asString(record.onboarding_state, 'response.onboarding_state');
  if (onboardingState !== 'pending' && onboardingState !== 'complete') {
    schemaError('response.onboarding_state', 'pending or complete');
  }
  return {
    device_id: asString(record.device_id, 'response.device_id'),
    display_name: asNullableString(record.display_name, 'response.display_name'),
    revision: asInteger(record.revision, 'response.revision'),
    router_type: 'routeros',
    router_host: asString(record.router_host, 'response.router_host'),
    router_port: asInteger(record.router_port, 'response.router_port'),
    router_scheme: parseScheme(record.router_scheme, 'response.router_scheme'),
    router_username: asString(record.router_username, 'response.router_username'),
    password_set: asBoolean(record.password_set, 'response.password_set'),
    accept_invalid_certs: asBoolean(record.accept_invalid_certs, 'response.accept_invalid_certs'),
    poll_interval_secs: asInteger(record.poll_interval_secs, 'response.poll_interval_secs'),
    onboarding_state: onboardingState,
    wizard_completed: asBoolean(record.wizard_completed, 'response.wizard_completed'),
    allow_insecure_router_http: asBoolean(
      record.allow_insecure_router_http,
      'response.allow_insecure_router_http',
    ),
  };
}

interface ManagedDeviceConfigState {
  revision: number | null;
  mutationEpoch: number;
  queue: Promise<void>;
}

let latestServiceRevision: number | null = null;
let serviceMutationQueue: Promise<void> = Promise.resolve();
let serviceMutationEpoch = 0;

// Configuration state is bounded by the managed registry and by the
// authenticated session. A tombstone prevents a late response from recreating
// state for a device that was deleted while a request was in flight.
const managedDeviceConfigStates = new Map<string, ManagedDeviceConfigState>();
const invalidatedManagedDeviceConfigIds = new Set<string>();
let configSessionEpoch = 0;

function staleMutationError(): ApiError {
  return new ApiError(409, {
    code: 'stale_config_mutation',
    message: 'Configuration changed before this update could be sent',
    fields: {},
    request_id: '',
  });
}

function invalidatedDeviceConfigError(): ApiError {
  return new ApiError(409, {
    code: 'device_config_invalidated',
    message: 'Managed device configuration is no longer available',
    fields: {},
    request_id: '',
  });
}

function requireManagedDeviceConfigState(deviceId: string): ManagedDeviceConfigState {
  if (invalidatedManagedDeviceConfigIds.has(deviceId)) throw invalidatedDeviceConfigError();
  const existing = managedDeviceConfigStates.get(deviceId);
  if (existing) return existing;
  const created: ManagedDeviceConfigState = {
    revision: null,
    mutationEpoch: 0,
    queue: Promise.resolve(),
  };
  managedDeviceConfigStates.set(deviceId, created);
  return created;
}

function isCurrentManagedDeviceConfigState(
  deviceId: string,
  state: ManagedDeviceConfigState,
  sessionEpoch: number,
): boolean {
  return sessionEpoch === configSessionEpoch
    && !invalidatedManagedDeviceConfigIds.has(deviceId)
    && managedDeviceConfigStates.get(deviceId) === state;
}

/** Reads may repeat a revision but never lower a known one. */
function advanceRevision(state: ManagedDeviceConfigState, revision: number): void {
  if (state.revision === null || revision > state.revision) state.revision = revision;
}

function advanceServiceRevision(revision: number): void {
  if (latestServiceRevision === null || revision > latestServiceRevision) {
    latestServiceRevision = revision;
  }
}

export async function fetchServiceConfig(signal?: AbortSignal): Promise<ServiceConfig> {
  const sessionEpoch = configSessionEpoch;
  const config = await apiRequest('/config', parseServiceConfig, { signal });
  if (sessionEpoch === configSessionEpoch && !signal?.aborted) {
    advanceServiceRevision(config.revision);
  }
  return config;
}

export async function updateServiceConfig(
  patch: Record<string, unknown>,
): Promise<ConfigUpdateResult> {
  const sessionEpoch = configSessionEpoch;
  const operationEpoch = serviceMutationEpoch;
  const requireCurrent = () => {
    if (sessionEpoch !== configSessionEpoch || operationEpoch !== serviceMutationEpoch) {
      throw staleMutationError();
    }
  };
  const operation = serviceMutationQueue.then(async () => {
    requireCurrent();
    if (latestServiceRevision === null) {
      await fetchServiceConfig();
      requireCurrent();
    }
    const expectedRevision = latestServiceRevision;
    if (expectedRevision === null) throw new ApiSchemaError('Configuration revision is unavailable');

    try {
      const result = await apiRequest('/config', parseConfigUpdate, {
        method: 'PUT',
        body: { ...patch, expected_revision: expectedRevision },
      });
      if (sessionEpoch === configSessionEpoch) advanceServiceRevision(result.revision);
      return result;
    } catch (error) {
      if (
        error instanceof ApiError
        && error.status === 409
        && sessionEpoch === configSessionEpoch
      ) {
        serviceMutationEpoch++;
        await fetchServiceConfig().catch(() => undefined);
      }
      throw error;
    }
  });
  serviceMutationQueue = operation.then(() => undefined, () => undefined);
  return operation;
}

export async function listManagedDevices(signal?: AbortSignal): Promise<ManagedDeviceSummary[]> {
  return apiRequest('/managed-devices', (value) => {
    return arrayOf(value, 'response', parseManagedDeviceSummary);
  }, { signal });
}

/** Detail for one managed or already-deleted device; history-only rows are 409. */
export async function fetchManagedDevice(
  deviceId: string,
  signal?: AbortSignal,
): Promise<ManagedDeviceSummary> {
  return apiRequest(
    `/managed-devices/${encodeURIComponent(deviceId)}`,
    value => parseManagedDeviceSummary(value),
    { signal },
  );
}

/** Retires a managed device. History is retained by the backend. */
export async function deleteManagedDevice(deviceId: string): Promise<void> {
  return apiRequest(
    `/managed-devices/${encodeURIComponent(deviceId)}`,
    parseVoid,
    { method: 'DELETE' },
  );
}

export async function fetchManagedDeviceConfig(
  deviceId: string,
  signal?: AbortSignal,
): Promise<ManagedDeviceConfigView> {
  const sessionEpoch = configSessionEpoch;
  const state = requireManagedDeviceConfigState(deviceId);
  const config = await apiRequest(
    `/managed-devices/${encodeURIComponent(deviceId)}/config`,
    parseManagedDeviceConfig,
    { signal },
  );
  if (!signal?.aborted && isCurrentManagedDeviceConfigState(deviceId, state, sessionEpoch)) {
    advanceRevision(state, config.revision);
  }
  return config;
}

export async function registerManagedDevice(
  payload: RegisterManagedDeviceRequest,
): Promise<ManagedDeviceSummary> {
  const sessionEpoch = configSessionEpoch;
  const summary = await apiRequest('/managed-devices', (value) => {
    return parseManagedDeviceSummary(value);
  }, { method: 'POST', body: payload });
  if (
    typeof payload.workspace_id === 'string'
    && summary.workspace_id !== payload.workspace_id
  ) {
    throw new ApiSchemaError('Registration response does not match the requested workspace');
  }
  if (
    sessionEpoch === configSessionEpoch
    && !invalidatedManagedDeviceConfigIds.has(summary.device_id)
  ) {
    const revision = summary.config_revision ?? 0;
    const state = managedDeviceConfigStates.get(summary.device_id);
    if (state) advanceRevision(state, revision);
    else {
      managedDeviceConfigStates.set(summary.device_id, {
        revision,
        mutationEpoch: 0,
        queue: Promise.resolve(),
      });
    }
  }
  return summary;
}

export async function updateManagedDeviceConfig(
  deviceId: string,
  patch: ManagedDeviceConfigPatch,
): Promise<ConfigUpdateResult> {
  const state = requireManagedDeviceConfigState(deviceId);
  const sessionEpoch = configSessionEpoch;
  const operationEpoch = state.mutationEpoch;
  const requireCurrent = () => {
    if (
      !isCurrentManagedDeviceConfigState(deviceId, state, sessionEpoch)
      || state.mutationEpoch !== operationEpoch
    ) {
      throw staleMutationError();
    }
  };
  const operation = state.queue.then(async () => {
    requireCurrent();
    if (state.revision === null) {
      await fetchManagedDeviceConfig(deviceId);
      requireCurrent();
    }
    const expectedRevision = state.revision;
    if (expectedRevision === null) {
      throw new ApiSchemaError(`Managed device ${deviceId} revision is unavailable`);
    }
    try {
      const result = await apiRequest(
        `/managed-devices/${encodeURIComponent(deviceId)}/config`,
        parseConfigUpdate,
        { method: 'PUT', body: { ...patch, expected_revision: expectedRevision } },
      );
      if (isCurrentManagedDeviceConfigState(deviceId, state, sessionEpoch)) {
        advanceRevision(state, result.revision);
      }
      return result;
    } catch (error) {
      if (
        error instanceof ApiError
        && error.status === 409
        && isCurrentManagedDeviceConfigState(deviceId, state, sessionEpoch)
      ) {
        state.mutationEpoch++;
        await fetchManagedDeviceConfig(deviceId).catch(() => undefined);
      }
      throw error;
    }
  });
  const settled = operation.then(() => undefined, () => undefined);
  // A deleted or reset device must not receive a resurrected queue.
  if (managedDeviceConfigStates.get(deviceId) === state) state.queue = settled;
  return operation;
}

/**
 * Ends an editing session without discarding the device's revision: already
 * sent work may finish, unsent queued work is rejected.
 */
export function invalidateQueuedManagedDeviceConfig(deviceId: string): void {
  const state = managedDeviceConfigStates.get(deviceId);
  if (state) state.mutationEpoch++;
}

/**
 * Deletes a device's configuration state. New reads and mutations reject
 * without a request, and late responses cannot recreate the entry.
 */
export function invalidateManagedDeviceConfig(deviceId: string): void {
  const state = managedDeviceConfigStates.get(deviceId);
  if (state) state.mutationEpoch++;
  managedDeviceConfigStates.delete(deviceId);
  invalidatedManagedDeviceConfigIds.add(deviceId);
}

/** Bounds configuration state by the current managed registry. */
export function retainManagedDeviceConfig(deviceIds: readonly string[]): void {
  const allowed = new Set(deviceIds);
  for (const deviceId of allowed) invalidatedManagedDeviceConfigIds.delete(deviceId);
  for (const [deviceId, state] of managedDeviceConfigStates) {
    if (allowed.has(deviceId)) continue;
    state.mutationEpoch++;
    managedDeviceConfigStates.delete(deviceId);
  }
}

/** Logout and session expiry boundary for every configuration revision. */
export function resetConfigState(): void {
  configSessionEpoch++;
  latestServiceRevision = null;
  serviceMutationEpoch = 0;
  serviceMutationQueue = Promise.resolve();
  for (const state of managedDeviceConfigStates.values()) state.mutationEpoch++;
  managedDeviceConfigStates.clear();
  invalidatedManagedDeviceConfigIds.clear();
}

export async function testManagedDeviceDraft(
  draft: DeviceConnectionDraft,
  signal?: AbortSignal,
): Promise<ConnectionTestResult> {
  return apiRequest('/managed-devices/test-connection', parseConnectionTest, {
    method: 'POST',
    body: draft,
    timeoutMs: 30_000,
    signal,
  });
}

export async function testManagedDeviceSaved(
  deviceId: string,
  signal?: AbortSignal,
): Promise<ConnectionTestResult> {
  return apiRequest(
    `/managed-devices/${encodeURIComponent(deviceId)}/test-connection`,
    parseConnectionTest,
    { method: 'POST', body: {}, timeoutMs: 30_000, signal },
  );
}

// Workspaces

export interface WorkspaceSummary {
  workspace_id: string;
  name: string;
  description: string | null;
  revision: number;
  device_count: number;
  /** Zero until the v10 asset schema exists. */
  asset_count: number;
  created_at_ms: number;
  updated_at_ms: number;
}

export type WorkspaceDetail = WorkspaceSummary;

export interface WorkspaceCreateRequest {
  name: string;
  description?: string | null;
}

export interface WorkspaceMetadataPatch {
  name?: string;
  /** Omitted keeps the stored value; explicit null clears it. */
  description?: string | null;
}

export interface WorkspaceUpdateRequest extends WorkspaceMetadataPatch {
  expected_revision: number;
}

export interface PageInfo {
  limit: number;
  cursor: string | null;
  next_cursor: string | null;
  has_more: boolean;
}

/** A managed device as returned by a workspace membership page. */
export interface WorkspaceMember extends ManagedDeviceSummary {
  workspace_id: string;
  added_at_ms: number;
}

export interface WorkspaceMembershipPage {
  devices: WorkspaceMember[];
  total: number;
  page: PageInfo;
}

export interface WorkspaceMemberPageOptions {
  limit?: number;
  /** Opaque `wm1:` cursor. It is forwarded unchanged and never constructed here. */
  cursor?: string | null;
}

export interface WorkspaceDeviceMove {
  workspace_id: string;
  device_id: string;
}

function parseWorkspace(value: unknown, path = 'response', expectedId?: string): WorkspaceSummary {
  const record = asRecord(value, path);
  if (expectedId !== undefined && record.workspace_id !== expectedId) {
    schemaError(`${path}.workspace_id`, `the workspace ${expectedId}`);
  }
  return {
    workspace_id: asString(record.workspace_id, `${path}.workspace_id`),
    name: asString(record.name, `${path}.name`),
    description: asNullableString(record.description, `${path}.description`),
    revision: asInteger(record.revision, `${path}.revision`),
    device_count: asInteger(record.device_count, `${path}.device_count`),
    asset_count: asInteger(record.asset_count, `${path}.asset_count`),
    created_at_ms: asInteger(record.created_at_ms, `${path}.created_at_ms`),
    updated_at_ms: asInteger(record.updated_at_ms, `${path}.updated_at_ms`),
  };
}

function parsePageInfo(value: unknown, path: string): PageInfo {
  const record = asRecord(value, path);
  const cursor = asNullableString(record.cursor, `${path}.cursor`);
  const nextCursor = asNullableString(record.next_cursor, `${path}.next_cursor`);
  const hasMore = asBoolean(record.has_more, `${path}.has_more`);
  // The server's completeness flag and cursor must agree; otherwise a caller
  // could either stop early or follow a nonexistent cursor.
  if (hasMore !== (nextCursor !== null)) {
    schemaError(`${path}.has_more`, 'to agree with next_cursor');
  }
  return {
    limit: asInteger(record.limit, `${path}.limit`),
    cursor,
    next_cursor: nextCursor,
    has_more: hasMore,
  };
}

function parseWorkspaceMember(
  value: unknown,
  path: string,
  workspaceId: string,
): WorkspaceMember {
  const summary = parseManagedDeviceSummary(value, path);
  // The page's scope is authoritative; a member from another workspace would
  // be a backend contract violation, not data this client may display.
  if (summary.workspace_id !== workspaceId) {
    schemaError(`${path}.workspace_id`, `the workspace ${workspaceId}`);
  }
  return {
    ...summary,
    workspace_id: workspaceId,
    added_at_ms: asInteger(asRecord(value, path).added_at_ms, `${path}.added_at_ms`),
  };
}

function parseWorkspaceMembershipPage(
  value: unknown,
  workspaceId: string,
): WorkspaceMembershipPage {
  const record = asRecord(value);
  return {
    devices: arrayOf(
      record.devices,
      'response.devices',
      (device, path) => parseWorkspaceMember(device, path, workspaceId),
    ),
    total: asInteger(record.total, 'response.total'),
    page: parsePageInfo(record.page, 'response.page'),
  };
}

function parseWorkspaceDeviceMove(value: unknown, path = 'response'): WorkspaceDeviceMove {
  const record = asRecord(value, path);
  return {
    workspace_id: asString(record.workspace_id, `${path}.workspace_id`),
    device_id: asString(record.device_id, `${path}.device_id`),
  };
}

export async function listWorkspaces(signal?: AbortSignal): Promise<WorkspaceSummary[]> {
  return apiRequest(
    '/workspaces',
    value => arrayOf(value, 'response', parseWorkspace),
    { signal },
  );
}

export async function createWorkspace(
  payload: WorkspaceCreateRequest,
  signal?: AbortSignal,
): Promise<WorkspaceDetail> {
  return apiRequest('/workspaces', parseWorkspace, {
    method: 'POST',
    body: payload,
    signal,
  });
}

export async function fetchWorkspace(
  workspaceId: string,
  signal?: AbortSignal,
): Promise<WorkspaceDetail> {
  return apiRequest(
    `/workspaces/${encodeURIComponent(workspaceId)}`,
    value => parseWorkspace(value, 'response', workspaceId),
    { signal },
  );
}

export async function updateWorkspace(
  workspaceId: string,
  request: WorkspaceUpdateRequest,
): Promise<WorkspaceDetail> {
  if (!Number.isSafeInteger(request.expected_revision) || request.expected_revision < 0) {
    throw new RangeError('expected_revision must be a non-negative safe integer');
  }
  return apiRequest(
    `/workspaces/${encodeURIComponent(workspaceId)}`,
    value => parseWorkspace(value, 'response', workspaceId),
    { method: 'PUT', body: request },
  );
}

export async function deleteWorkspace(
  workspaceId: string,
  expectedRevision: number,
): Promise<void> {
  if (!Number.isSafeInteger(expectedRevision) || expectedRevision < 0) {
    throw new RangeError('expected_revision must be a non-negative safe integer');
  }
  const query = new URLSearchParams({ expected_revision: String(expectedRevision) });
  return apiRequest(
    `/workspaces/${encodeURIComponent(workspaceId)}?${query.toString()}`,
    parseVoid,
    { method: 'DELETE' },
  );
}

export async function listWorkspaceDevices(
  workspaceId: string,
  options: WorkspaceMemberPageOptions = {},
  signal?: AbortSignal,
): Promise<WorkspaceMembershipPage> {
  const query = new URLSearchParams();
  if (options.limit !== undefined) query.set('limit', String(options.limit));
  if (options.cursor !== undefined && options.cursor !== null) {
    query.set('cursor', options.cursor);
  }
  const suffix = query.size === 0 ? '' : `?${query.toString()}`;
  return apiRequest(
    `/workspaces/${encodeURIComponent(workspaceId)}/devices${suffix}`,
    value => parseWorkspaceMembershipPage(value, workspaceId),
    { signal },
  );
}

/** Moves one managed device into the workspace; the backend operation is idempotent. */
export async function moveWorkspaceDevice(
  workspaceId: string,
  deviceId: string,
): Promise<WorkspaceDeviceMove> {
  const result = await apiRequest(
    `/workspaces/${encodeURIComponent(workspaceId)}/devices/${encodeURIComponent(deviceId)}`,
    parseWorkspaceDeviceMove,
    { method: 'PUT', body: {} },
  );
  if (result.workspace_id !== workspaceId || result.device_id !== deviceId) {
    throw new ApiSchemaError('Workspace move response does not match the requested membership');
  }
  return result;
}

// Workspace topology

export type AssetKind =
  | 'router'
  | 'switch'
  | 'access_point'
  | 'server'
  | 'host'
  | 'unknown';
export type PortMedium = 'copper' | 'fiber' | 'wireless' | 'virtual' | 'unknown';
export type LinkRelation =
  | 'physical'
  | 'wireless'
  | 'lag'
  | 'vlan_trunk'
  | 'tunnel'
  | 'logical'
  | 'unknown';
export type LinkLayer = 'physical' | 'logical';
export type LinkProvenance = 'manual' | 'observed' | 'inferred';

const ASSET_KIND_VALUES: Record<AssetKind, true> = {
  router: true,
  switch: true,
  access_point: true,
  server: true,
  host: true,
  unknown: true,
};
const PORT_MEDIUM_VALUES: Record<PortMedium, true> = {
  copper: true,
  fiber: true,
  wireless: true,
  virtual: true,
  unknown: true,
};
const LINK_RELATION_VALUES: Record<LinkRelation, true> = {
  physical: true,
  wireless: true,
  lag: true,
  vlan_trunk: true,
  tunnel: true,
  logical: true,
  unknown: true,
};
const LINK_LAYER_VALUES: Record<LinkLayer, true> = {
  physical: true,
  logical: true,
};
const LINK_PROVENANCE_VALUES: Record<LinkProvenance, true> = {
  manual: true,
  observed: true,
  inferred: true,
};

export interface WorkspaceAsset {
  asset_id: string;
  workspace_id: string;
  kind: AssetKind;
  name: string;
  description: string | null;
  vendor: string | null;
  model: string | null;
  serial: string | null;
  management_address: string | null;
  /** True only for the asset owned by a managed device. */
  managed: boolean;
  device_id: string | null;
  revision: number;
  created_at_ms: number;
  updated_at_ms: number;
}

export interface WorkspacePort {
  port_id: string;
  asset_id: string;
  label: string;
  medium: PortMedium;
  /** True when the port is projected from a polled router interface. */
  observed: boolean;
  active: boolean;
  interface_key: string | null;
  notes: string | null;
  revision: number;
}

export interface WorkspaceLinkEndpoint {
  asset_id: string;
  port_id: string | null;
}

export interface WorkspaceLink {
  link_id: string;
  workspace_id: string;
  source: WorkspaceLinkEndpoint;
  target: WorkspaceLinkEndpoint;
  relation: LinkRelation;
  layer: LinkLayer;
  /** Manual links are declared connectivity, never verified link state. */
  provenance: LinkProvenance;
  confidence: number | null;
  evidence: string | null;
  label: string | null;
  notes: string | null;
  first_seen_at_ms: number | null;
  last_seen_at_ms: number | null;
  revision: number;
}

export interface LayoutPosition {
  asset_id: string;
  x: number;
  y: number;
}

export interface LayoutViewport {
  x: number;
  y: number;
  zoom: number;
}

export interface WorkspaceLayout {
  layout_id: string;
  revision: number;
  viewport: LayoutViewport;
  positions: LayoutPosition[];
  stored_count: number;
  asset_count: number;
  /** True only when every workspace asset has a stored position. */
  complete: boolean;
}

/** Identity of an off-page link endpoint; not an asset payload. */
export interface AssetReference {
  asset_id: string;
  name: string;
  kind: AssetKind;
  managed: boolean;
}

export interface TopologyTotals {
  asset_count: number;
  link_count: number;
}

export interface TopologySnapshot {
  workspace_id: string;
  page: PageInfo;
  totals: TopologyTotals;
  /** True only when this response contains every asset and incident link. */
  graph_complete: boolean;
  assets: WorkspaceAsset[];
  links: WorkspaceLink[];
  asset_refs: AssetReference[];
  links_complete: boolean;
  layout: WorkspaceLayout;
}

export interface WorkspaceAssetPage {
  assets: WorkspaceAsset[];
  total: number;
  page: PageInfo;
}

export interface WorkspacePortPage {
  ports: WorkspacePort[];
  total: number;
  page: PageInfo;
}

export interface WorkspaceAssetPageOptions {
  limit?: number;
  cursor?: string | null;
}

export interface WorkspacePortPageOptions {
  limit?: number;
  cursor?: string | null;
}

export interface TopologySnapshotOptions {
  limit?: number;
  cursor?: string | null;
  link_limit?: number;
}

export interface AssetCounts {
  router: number;
  switch: number;
  access_point: number;
  server: number;
  host: number;
  unknown: number;
}

export interface ManagedDeviceCounts {
  ready: number;
  degraded: number;
  starting: number;
  stopped: number;
}

export interface LinkCounts {
  manual: number;
  observed: number;
  inferred: number;
}

export interface WorkspaceOverview {
  workspace_id: string;
  asset_counts: AssetCounts;
  managed_device_counts: ManagedDeviceCounts;
  unmonitored_asset_count: number;
  link_counts: LinkCounts;
}

export interface WorkspaceAssetCreateRequest {
  kind: AssetKind;
  name: string;
  description?: string | null;
  vendor?: string | null;
  model?: string | null;
  serial?: string | null;
  management_address?: string | null;
}

export interface WorkspaceAssetUpdateRequest {
  kind?: AssetKind;
  name?: string;
  description?: string | null;
  vendor?: string | null;
  model?: string | null;
  serial?: string | null;
  management_address?: string | null;
  expected_revision: number;
}

export interface WorkspacePortCreateRequest {
  label: string;
  medium?: PortMedium;
  notes?: string | null;
}

export interface WorkspacePortUpdateRequest {
  label?: string;
  medium?: PortMedium;
  notes?: string | null;
  expected_revision: number;
}

export interface WorkspaceLinkCreateRequest {
  source: WorkspaceLinkEndpoint;
  target: WorkspaceLinkEndpoint;
  relation: LinkRelation;
  layer?: LinkLayer;
  label?: string | null;
  notes?: string | null;
}

export interface WorkspaceLinkUpdateRequest {
  source?: WorkspaceLinkEndpoint;
  target?: WorkspaceLinkEndpoint;
  relation?: LinkRelation;
  layer?: LinkLayer;
  label?: string | null;
  notes?: string | null;
  expected_revision: number;
}

export interface WorkspaceLayoutWriteRequest {
  expected_revision: number;
  viewport: LayoutViewport;
  /** Full replacement: an omitted asset becomes unplaced. */
  positions: LayoutPosition[];
}

function asEnum<T extends string>(
  value: unknown,
  allowed: Record<T, true>,
  path: string,
  label: string,
): T {
  const candidate = asString(value, path);
  if (!Object.prototype.hasOwnProperty.call(allowed, candidate)) {
    return schemaError(path, label);
  }
  return candidate as T;
}

function asIntegerRecord(
  value: unknown,
  keys: readonly string[],
  path: string,
): Record<string, number> {
  const record = asRecord(value, path);
  const parsed: Record<string, number> = {};
  for (const key of keys) {
    parsed[key] = asInteger(record[key], `${path}.${key}`);
  }
  return parsed;
}

function parseWorkspaceAsset(value: unknown, path = 'response'): WorkspaceAsset {
  const record = asRecord(value, path);
  return {
    asset_id: asString(record.asset_id, `${path}.asset_id`),
    workspace_id: asString(record.workspace_id, `${path}.workspace_id`),
    kind: asEnum(record.kind, ASSET_KIND_VALUES, `${path}.kind`, 'asset kind'),
    name: asString(record.name, `${path}.name`),
    description: asNullableString(record.description, `${path}.description`),
    vendor: asNullableString(record.vendor, `${path}.vendor`),
    model: asNullableString(record.model, `${path}.model`),
    serial: asNullableString(record.serial, `${path}.serial`),
    management_address: asNullableString(
      record.management_address,
      `${path}.management_address`,
    ),
    managed: asBoolean(record.managed, `${path}.managed`),
    device_id: asNullableString(record.device_id, `${path}.device_id`),
    revision: asInteger(record.revision, `${path}.revision`),
    created_at_ms: asInteger(record.created_at_ms, `${path}.created_at_ms`),
    updated_at_ms: asInteger(record.updated_at_ms, `${path}.updated_at_ms`),
  };
}

function parseWorkspacePort(value: unknown, path = 'response'): WorkspacePort {
  const record = asRecord(value, path);
  return {
    port_id: asString(record.port_id, `${path}.port_id`),
    asset_id: asString(record.asset_id, `${path}.asset_id`),
    label: asString(record.label, `${path}.label`),
    medium: asEnum(record.medium, PORT_MEDIUM_VALUES, `${path}.medium`, 'port medium'),
    observed: asBoolean(record.observed, `${path}.observed`),
    active: asBoolean(record.active, `${path}.active`),
    interface_key: asNullableString(record.interface_key, `${path}.interface_key`),
    notes: asNullableString(record.notes, `${path}.notes`),
    revision: asInteger(record.revision, `${path}.revision`),
  };
}

function parseLinkEndpoint(value: unknown, path: string): WorkspaceLinkEndpoint {
  const record = asRecord(value, path);
  return {
    asset_id: asString(record.asset_id, `${path}.asset_id`),
    port_id: asNullableString(record.port_id, `${path}.port_id`),
  };
}

function parseWorkspaceLink(value: unknown, path = 'response'): WorkspaceLink {
  const record = asRecord(value, path);
  return {
    link_id: asString(record.link_id, `${path}.link_id`),
    workspace_id: asString(record.workspace_id, `${path}.workspace_id`),
    source: parseLinkEndpoint(record.source, `${path}.source`),
    target: parseLinkEndpoint(record.target, `${path}.target`),
    relation: asEnum(
      record.relation,
      LINK_RELATION_VALUES,
      `${path}.relation`,
      'link relation',
    ),
    layer: asEnum(record.layer, LINK_LAYER_VALUES, `${path}.layer`, 'link layer'),
    provenance: asEnum(
      record.provenance,
      LINK_PROVENANCE_VALUES,
      `${path}.provenance`,
      'link provenance',
    ),
    confidence: record.confidence === null
      ? null
      : asNumber(record.confidence, `${path}.confidence`),
    evidence: asNullableString(record.evidence, `${path}.evidence`),
    label: asNullableString(record.label, `${path}.label`),
    notes: asNullableString(record.notes, `${path}.notes`),
    first_seen_at_ms: record.first_seen_at_ms === null
      ? null
      : asInteger(record.first_seen_at_ms, `${path}.first_seen_at_ms`),
    last_seen_at_ms: record.last_seen_at_ms === null
      ? null
      : asInteger(record.last_seen_at_ms, `${path}.last_seen_at_ms`),
    revision: asInteger(record.revision, `${path}.revision`),
  };
}

function parseLayoutPosition(value: unknown, path: string): LayoutPosition {
  const record = asRecord(value, path);
  return {
    asset_id: asString(record.asset_id, `${path}.asset_id`),
    x: asNumber(record.x, `${path}.x`),
    y: asNumber(record.y, `${path}.y`),
  };
}

function parseWorkspaceLayout(value: unknown, path = 'response'): WorkspaceLayout {
  const record = asRecord(value, path);
  const viewport = asRecord(record.viewport, `${path}.viewport`);
  return {
    layout_id: asString(record.layout_id, `${path}.layout_id`),
    revision: asInteger(record.revision, `${path}.revision`),
    viewport: {
      x: asNumber(viewport.x, `${path}.viewport.x`),
      y: asNumber(viewport.y, `${path}.viewport.y`),
      zoom: asNumber(viewport.zoom, `${path}.viewport.zoom`),
    },
    positions: arrayOf(
      record.positions,
      `${path}.positions`,
      parseLayoutPosition,
    ),
    stored_count: asInteger(record.stored_count, `${path}.stored_count`),
    asset_count: asInteger(record.asset_count, `${path}.asset_count`),
    complete: asBoolean(record.complete, `${path}.complete`),
  };
}

function parseWorkspaceAssetPage(value: unknown, workspaceId: string): WorkspaceAssetPage {
  const record = asRecord(value);
  return {
    assets: arrayOf(record.assets, 'response.assets', (asset, path) => {
      const parsed = parseWorkspaceAsset(asset, path);
      // The page's scope is authoritative; an asset from another workspace is
      // a backend contract violation, not data this client may display.
      if (parsed.workspace_id !== workspaceId) {
        schemaError(`${path}.workspace_id`, `the workspace ${workspaceId}`);
      }
      return parsed;
    }),
    total: asInteger(record.total, 'response.total'),
    page: parsePageInfo(record.page, 'response.page'),
  };
}

function parseWorkspacePortPage(
  value: unknown,
  assetId: string,
): WorkspacePortPage {
  const record = asRecord(value);
  return {
    ports: arrayOf(record.ports, 'response.ports', (port, path) => {
      const parsed = parseWorkspacePort(port, path);
      if (parsed.asset_id !== assetId) {
        schemaError(`${path}.asset_id`, `the asset ${assetId}`);
      }
      return parsed;
    }),
    total: asInteger(record.total, 'response.total'),
    page: parsePageInfo(record.page, 'response.page'),
  };
}

function parseAssetReference(value: unknown, path: string): AssetReference {
  const record = asRecord(value, path);
  return {
    asset_id: asString(record.asset_id, `${path}.asset_id`),
    name: asString(record.name, `${path}.name`),
    kind: asEnum(record.kind, ASSET_KIND_VALUES, `${path}.kind`, 'asset kind'),
    managed: asBoolean(record.managed, `${path}.managed`),
  };
}

function parseTopologySnapshot(value: unknown, workspaceId: string): TopologySnapshot {
  const record = asRecord(value);
  if (record.workspace_id !== workspaceId) {
    schemaError('response.workspace_id', `the workspace ${workspaceId}`);
  }
  const page = parsePageInfo(record.page, 'response.page');
  const totalsRecord = asRecord(record.totals, 'response.totals');
  const totals: TopologyTotals = {
    asset_count: asInteger(totalsRecord.asset_count, 'response.totals.asset_count'),
    link_count: asInteger(totalsRecord.link_count, 'response.totals.link_count'),
  };
  const assets = arrayOf(record.assets, 'response.assets', (asset, path) => {
    const parsed = parseWorkspaceAsset(asset, path);
    if (parsed.workspace_id !== workspaceId) {
      schemaError(`${path}.workspace_id`, `the workspace ${workspaceId}`);
    }
    return parsed;
  });
  const links = arrayOf(record.links, 'response.links', (link, path) => {
    const parsed = parseWorkspaceLink(link, path);
    if (parsed.workspace_id !== workspaceId) {
      schemaError(`${path}.workspace_id`, `the workspace ${workspaceId}`);
    }
    return parsed;
  });
  const assetRefs = arrayOf(
    record.asset_refs,
    'response.asset_refs',
    parseAssetReference,
  );
  const linksComplete = asBoolean(record.links_complete, 'response.links_complete');
  const graphComplete = asBoolean(record.graph_complete, 'response.graph_complete');
  const layout = parseWorkspaceLayout(record.layout, 'response.layout');
  const assetIds = new Set(assets.map(asset => asset.asset_id));
  const refIds = new Set(assetRefs.map(reference => reference.asset_id));
  const distinctLinkIds = new Set(links.map(link => link.link_id));
  for (const [index, link] of links.entries()) {
    for (const [side, endpoint] of [
      ['source', link.source],
      ['target', link.target],
    ] as const) {
      if (!assetIds.has(endpoint.asset_id) && !refIds.has(endpoint.asset_id)) {
        schemaError(
          `response.links[${index}].${side}.asset_id`,
          'an asset on the page or an asset reference',
        );
      }
    }
  }
  for (const [index, position] of layout.positions.entries()) {
    if (!assetIds.has(position.asset_id)) {
      schemaError(
        `response.layout.positions[${index}].asset_id`,
        'an asset in this page',
      );
    }
  }
  // A response may only claim the whole graph when it contains every asset and
  // every incident link; otherwise a caller could render a partial network as
  // complete. Duplicate ids do not inflate the returned asset or link count,
  // and a complete graph has no off-page endpoints, so it carries no refs.
  if (
    graphComplete
    && (
      page.has_more
      || !linksComplete
      || assets.length !== totals.asset_count
      || assetIds.size !== totals.asset_count
      || distinctLinkIds.size !== totals.link_count
      || assetRefs.length !== 0
    )
  ) {
    schemaError(
      'response.graph_complete',
      'a page that contains every distinct asset and incident link',
    );
  }
  return {
    workspace_id: workspaceId,
    page,
    totals,
    graph_complete: graphComplete,
    assets,
    links,
    asset_refs: assetRefs,
    links_complete: linksComplete,
    layout,
  };
}

function parseWorkspaceOverview(value: unknown, workspaceId: string): WorkspaceOverview {
  const record = asRecord(value);
  if (record.workspace_id !== workspaceId) {
    schemaError('response.workspace_id', `the workspace ${workspaceId}`);
  }
  const assetCounts = asIntegerRecord(
    record.asset_counts,
    ['router', 'switch', 'access_point', 'server', 'host', 'unknown'],
    'response.asset_counts',
  );
  const managedCounts = asIntegerRecord(
    record.managed_device_counts,
    ['ready', 'degraded', 'starting', 'stopped'],
    'response.managed_device_counts',
  );
  const linkCounts = asIntegerRecord(
    record.link_counts,
    ['manual', 'observed', 'inferred'],
    'response.link_counts',
  );
  return {
    workspace_id: workspaceId,
    asset_counts: {
      router: assetCounts.router,
      switch: assetCounts.switch,
      access_point: assetCounts.access_point,
      server: assetCounts.server,
      host: assetCounts.host,
      unknown: assetCounts.unknown,
    },
    managed_device_counts: {
      ready: managedCounts.ready,
      degraded: managedCounts.degraded,
      starting: managedCounts.starting,
      stopped: managedCounts.stopped,
    },
    unmonitored_asset_count: asInteger(
      record.unmonitored_asset_count,
      'response.unmonitored_asset_count',
    ),
    link_counts: {
      manual: linkCounts.manual,
      observed: linkCounts.observed,
      inferred: linkCounts.inferred,
    },
  };
}

function workspaceAssetPath(workspaceId: string, suffix = ''): string {
  return `/workspaces/${encodeURIComponent(workspaceId)}/assets${suffix}`;
}

function requireRevision(revision: number): void {
  if (!Number.isSafeInteger(revision) || revision < 0) {
    throw new RangeError('expected_revision must be a non-negative safe integer');
  }
}

export async function listWorkspaceAssets(
  workspaceId: string,
  options: WorkspaceAssetPageOptions = {},
  signal?: AbortSignal,
): Promise<WorkspaceAssetPage> {
  const query = new URLSearchParams();
  if (options.limit !== undefined) query.set('limit', String(options.limit));
  if (options.cursor !== undefined && options.cursor !== null) {
    query.set('cursor', options.cursor);
  }
  const suffix = query.size === 0 ? '' : `?${query.toString()}`;
  return apiRequest(
    `${workspaceAssetPath(workspaceId)}${suffix}`,
    value => parseWorkspaceAssetPage(value, workspaceId),
    { signal },
  );
}

export async function createWorkspaceAsset(
  workspaceId: string,
  payload: WorkspaceAssetCreateRequest,
  signal?: AbortSignal,
): Promise<WorkspaceAsset> {
  const asset = await apiRequest(
    workspaceAssetPath(workspaceId),
    parseWorkspaceAsset,
    { method: 'POST', body: payload, signal },
  );
  if (asset.workspace_id !== workspaceId) {
    throw new ApiSchemaError('Asset response does not match the requested workspace');
  }
  return asset;
}

export async function fetchWorkspaceAsset(
  workspaceId: string,
  assetId: string,
  signal?: AbortSignal,
): Promise<WorkspaceAsset> {
  const asset = await apiRequest(
    workspaceAssetPath(workspaceId, `/${encodeURIComponent(assetId)}`),
    parseWorkspaceAsset,
    { signal },
  );
  if (asset.workspace_id !== workspaceId || asset.asset_id !== assetId) {
    throw new ApiSchemaError('Asset response does not match the requested identity');
  }
  return asset;
}

export async function updateWorkspaceAsset(
  workspaceId: string,
  assetId: string,
  request: WorkspaceAssetUpdateRequest,
): Promise<WorkspaceAsset> {
  requireRevision(request.expected_revision);
  const asset = await apiRequest(
    workspaceAssetPath(workspaceId, `/${encodeURIComponent(assetId)}`),
    parseWorkspaceAsset,
    { method: 'PUT', body: request },
  );
  if (asset.workspace_id !== workspaceId || asset.asset_id !== assetId) {
    throw new ApiSchemaError('Asset response does not match the requested identity');
  }
  return asset;
}

export async function deleteWorkspaceAsset(
  workspaceId: string,
  assetId: string,
  expectedRevision: number,
): Promise<void> {
  requireRevision(expectedRevision);
  const query = new URLSearchParams({ expected_revision: String(expectedRevision) });
  return apiRequest(
    `${workspaceAssetPath(workspaceId, `/${encodeURIComponent(assetId)}`)}?${query.toString()}`,
    parseVoid,
    { method: 'DELETE' },
  );
}

function workspacePortPath(
  workspaceId: string,
  assetId: string,
  suffix = '',
): string {
  return (
    `/workspaces/${encodeURIComponent(workspaceId)}/assets/`
    + `${encodeURIComponent(assetId)}/ports${suffix}`
  );
}

export async function listWorkspacePorts(
  workspaceId: string,
  assetId: string,
  options: WorkspacePortPageOptions = {},
  signal?: AbortSignal,
): Promise<WorkspacePortPage> {
  const query = new URLSearchParams();
  if (options.limit !== undefined) query.set('limit', String(options.limit));
  if (options.cursor !== undefined && options.cursor !== null) {
    query.set('cursor', options.cursor);
  }
  const suffix = query.size === 0 ? '' : `?${query.toString()}`;
  return apiRequest(
    `${workspacePortPath(workspaceId, assetId)}${suffix}`,
    value => parseWorkspacePortPage(value, assetId),
    { signal },
  );
}

export async function createWorkspacePort(
  workspaceId: string,
  assetId: string,
  payload: WorkspacePortCreateRequest,
  signal?: AbortSignal,
): Promise<WorkspacePort> {
  const port = await apiRequest(
    workspacePortPath(workspaceId, assetId),
    parseWorkspacePort,
    { method: 'POST', body: payload, signal },
  );
  if (port.asset_id !== assetId) {
    throw new ApiSchemaError('Port response does not match the requested asset');
  }
  return port;
}

export async function updateWorkspacePort(
  workspaceId: string,
  assetId: string,
  portId: string,
  request: WorkspacePortUpdateRequest,
): Promise<WorkspacePort> {
  requireRevision(request.expected_revision);
  const port = await apiRequest(
    workspacePortPath(workspaceId, assetId, `/${encodeURIComponent(portId)}`),
    parseWorkspacePort,
    { method: 'PUT', body: request },
  );
  if (port.asset_id !== assetId || port.port_id !== portId) {
    throw new ApiSchemaError('Port response does not match the requested identity');
  }
  return port;
}

export async function deleteWorkspacePort(
  workspaceId: string,
  assetId: string,
  portId: string,
  expectedRevision: number,
): Promise<void> {
  requireRevision(expectedRevision);
  const query = new URLSearchParams({ expected_revision: String(expectedRevision) });
  return apiRequest(
    `${workspacePortPath(
      workspaceId,
      assetId,
      `/${encodeURIComponent(portId)}`,
    )}?${query.toString()}`,
    parseVoid,
    { method: 'DELETE' },
  );
}

function workspaceLinkPath(workspaceId: string, suffix = ''): string {
  return `/workspaces/${encodeURIComponent(workspaceId)}/links${suffix}`;
}

export async function createWorkspaceLink(
  workspaceId: string,
  payload: WorkspaceLinkCreateRequest,
  signal?: AbortSignal,
): Promise<WorkspaceLink> {
  const link = await apiRequest(
    workspaceLinkPath(workspaceId),
    parseWorkspaceLink,
    { method: 'POST', body: payload, signal },
  );
  if (link.workspace_id !== workspaceId) {
    throw new ApiSchemaError('Link response does not match the requested workspace');
  }
  return link;
}

export async function updateWorkspaceLink(
  workspaceId: string,
  linkId: string,
  request: WorkspaceLinkUpdateRequest,
): Promise<WorkspaceLink> {
  requireRevision(request.expected_revision);
  const link = await apiRequest(
    workspaceLinkPath(workspaceId, `/${encodeURIComponent(linkId)}`),
    parseWorkspaceLink,
    { method: 'PUT', body: request },
  );
  if (link.workspace_id !== workspaceId || link.link_id !== linkId) {
    throw new ApiSchemaError('Link response does not match the requested identity');
  }
  return link;
}

export async function deleteWorkspaceLink(
  workspaceId: string,
  linkId: string,
  expectedRevision: number,
): Promise<void> {
  requireRevision(expectedRevision);
  const query = new URLSearchParams({ expected_revision: String(expectedRevision) });
  return apiRequest(
    `${workspaceLinkPath(workspaceId, `/${encodeURIComponent(linkId)}`)}?${query.toString()}`,
    parseVoid,
    { method: 'DELETE' },
  );
}

export async function fetchWorkspaceTopology(
  workspaceId: string,
  options: TopologySnapshotOptions = {},
  signal?: AbortSignal,
): Promise<TopologySnapshot> {
  const query = new URLSearchParams();
  if (options.limit !== undefined) query.set('limit', String(options.limit));
  if (options.link_limit !== undefined) {
    query.set('link_limit', String(options.link_limit));
  }
  if (options.cursor !== undefined && options.cursor !== null) {
    query.set('cursor', options.cursor);
  }
  const suffix = query.size === 0 ? '' : `?${query.toString()}`;
  return apiRequest(
    `/workspaces/${encodeURIComponent(workspaceId)}/topology${suffix}`,
    value => parseTopologySnapshot(value, workspaceId),
    { signal },
  );
}

export async function fetchWorkspaceLayout(
  workspaceId: string,
  signal?: AbortSignal,
): Promise<WorkspaceLayout> {
  return apiRequest(
    `/workspaces/${encodeURIComponent(workspaceId)}/layout`,
    parseWorkspaceLayout,
    { signal },
  );
}

export async function saveWorkspaceLayout(
  workspaceId: string,
  request: WorkspaceLayoutWriteRequest,
  signal?: AbortSignal,
): Promise<WorkspaceLayout> {
  requireRevision(request.expected_revision);
  return apiRequest(
    `/workspaces/${encodeURIComponent(workspaceId)}/layout`,
    parseWorkspaceLayout,
    { method: 'PUT', body: request, signal },
  );
}

export async function fetchWorkspaceOverview(
  workspaceId: string,
  signal?: AbortSignal,
): Promise<WorkspaceOverview> {
  return apiRequest(
    `/workspaces/${encodeURIComponent(workspaceId)}/overview`,
    value => parseWorkspaceOverview(value, workspaceId),
    { signal },
  );
}

// Probe targets

export interface ProbeTarget {
  id?: number;
  name: string;
  host: string;
  category: string;
  sort_order?: number;
}

export interface ProbeTargetsResponse {
  targets: ProbeTarget[];
}

function parseProbe(value: unknown, path = 'response'): ProbeTarget {
  const record = asRecord(value, path);
  return {
    id: record.id === undefined ? undefined : asInteger(record.id, `${path}.id`),
    name: asString(record.name, `${path}.name`),
    host: asString(record.host, `${path}.host`),
    category: asString(record.category, `${path}.category`),
    sort_order: record.sort_order === undefined
      ? undefined
      : asInteger(record.sort_order, `${path}.sort_order`),
  };
}

function parseProbes(value: unknown): ProbeTargetsResponse {
  const record = asRecord(value);
  return { targets: arrayOf(record.targets, 'response.targets', parseProbe) };
}

export async function fetchProbeTargets(): Promise<ProbeTargetsResponse> {
  return apiRequest('/probes', parseProbes);
}

export async function updateProbeTargets(targets: ProbeTarget[]): Promise<ProbeTargetsResponse> {
  return apiRequest('/probes', parseProbes, { method: 'PUT', body: targets });
}

export async function resetProbeTargets(): Promise<ProbeTargetsResponse> {
  return apiRequest('/probes/reset', parseProbes, { method: 'POST' });
}

export function __resetApiStateForTests(): void {
  resetConfigState();
  authCookieQueue = Promise.resolve();
  authCookieIntent = 0;
}
