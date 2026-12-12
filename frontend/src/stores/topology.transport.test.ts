/// <reference types="node" />
import { once } from 'node:events';
import { createServer, type ServerResponse } from 'node:http';
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { fetchWorkspaceTopology, type WorkspaceLayoutWriteRequest } from '@/api';
import { deferred } from '@/test/deferred';
import { asset, layout, page, snapshot } from '@/test/topologyFixtures';
import { useAuthStore } from './auth';
import { useTopologyStore } from './topology';

const nativeFetch = globalThis.fetch;
const workspace = 'ws-a';
const server = createServer();
let store = useTopologyStore(createPinia());
let nextReply: ((response: ServerResponse) => void) | undefined;
let headers = deferred<void>();
let writes: WorkspaceLayoutWriteRequest[];
let revision: number;
let forbidden: boolean;

function authenticate() {
  const auth = useAuthStore();
  auth.state = 'authenticated';
  auth.user = {
    username: 'admin', display_name: 'Admin', role: 'admin', session_kind: 'standard',
    auth_method: 'password', provider_name: null, capabilities: ['read', 'configure'],
  };
}

function send(response: ServerResponse, data: unknown, status = 200) {
  const reply = nextReply;
  nextReply = undefined;
  if (reply) return reply(response);
  response.writeHead(status, { 'Content-Type': 'application/json' });
  response.end(JSON.stringify(data));
}

function stall(response: ServerResponse) {
  response.writeHead(200, { 'Content-Type': 'application/json' });
  response.write('{');
}

beforeEach(async () => {
  setActivePinia(createPinia());
  authenticate();
  store = useTopologyStore();
  revision = 3;
  forbidden = false;
  writes = [];
  let saved = layout([{ asset_id: 'a', x: 10, y: 10 }], { revision });
  server.on('request', async (request, response) => {
    const url = new URL(request.url!, 'http://localhost');
    if (request.method === 'GET') {
      const id = url.pathname.split('/')[3];
      const cursor = url.searchParams.get('cursor');
      send(response, snapshot([asset('a', { workspace_id: id })], [], {
        workspace_id: id, layout: saved,
        page: page({ cursor, has_more: !cursor, next_cursor: cursor ? null : 'wa1:next' }),
      }));
      return;
    }
    let text = '';
    request.setEncoding('utf8');
    for await (const chunk of request) text += chunk;
    const body: WorkspaceLayoutWriteRequest = JSON.parse(text);
    writes.push(body);
    if (forbidden) {
      send(response, { error: { code: 'forbidden', message: 'denied', request_id: '' } }, 403);
      return;
    }
    if (body.expected_revision !== revision) {
      send(response, { error: { code: 'revision_conflict', message: 'stale', request_id: '' } }, 409);
      return;
    }
    saved = layout(body.positions, { viewport: body.viewport, revision: ++revision });
    send(response, saved);
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const address = server.address();
  if (!address || typeof address === 'string') throw new Error('Missing HTTP listener');
  const origin = `http://127.0.0.1:${address.port}`;
  // Node fetch needs an absolute URL. Keep its real response stream and abort signal.
  vi.stubGlobal('fetch', vi.fn(async (path: string, init: RequestInit) => {
    const response = await nativeFetch(new URL(path, origin), init);
    headers.resolve();
    return response;
  }));
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
});

afterEach(async () => {
  store.clear();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  server.removeAllListeners('request');
  nextReply = undefined;
  const closed = once(server, 'close');
  server.close();
  server.closeAllConnections();
  await closed;
});

// Intercept one response at the HTTP boundary, after the server has applied CAS.
function interruptNext(reply: (response: ServerResponse) => void) {
  headers = deferred<void>();
  nextReply = reply;
}

it('holds subsequent edits after a PUT body timeout, then stops on CAS conflict until reload succeeds', async () => {
  await store.load(workspace);
  const record = store.recordFor(workspace)!;
  store.setAssetPosition(workspace, 'a', 20, 20);
  interruptNext(stall);
  const saving = store.saveLayout(workspace);
  await headers.promise;
  expect(revision).toBe(4);
  await vi.advanceTimersByTimeAsync(14_900);
  store.setAssetPosition(workspace, 'a', 30, 30);
  await vi.advanceTimersByTimeAsync(100);
  await saving;
  expect(record).toMatchObject({
    saving: false, dirty: true, layoutRevision: 3, positions: { a: { x: 30 } },
    saveError: { kind: 'retry', message: expect.stringContaining('尚未确认') },
  });
  await vi.advanceTimersByTimeAsync(1_000);
  store.setAssetPosition(workspace, 'a', 40, 40);
  await vi.advanceTimersByTimeAsync(1_000);
  expect(fetch).toHaveBeenCalledTimes(2);
  expect(writes).toHaveLength(1);
  await store.saveLayout(workspace);
  expect(writes.map(body => [body.expected_revision, body.positions[0].x])).toEqual([[3, 20], [3, 40]]);
  expect(record.saveError?.kind).toBe('conflict');
  interruptNext(stall);
  const reload = store.reloadLayout(workspace);
  await headers.promise;
  await vi.advanceTimersByTimeAsync(15_000);
  await reload;
  expect(record).toMatchObject({
    loadState: 'error', dirty: true, layoutRevision: 3, positions: { a: { x: 40 } }, saveError: { kind: 'conflict' },
  });
  await store.saveLayout(workspace);
  expect(writes).toHaveLength(2);
  await store.reloadLayout(workspace);
  expect(record).toMatchObject({
    loadState: 'ready', dirty: false, layoutRevision: 4, positions: { a: { x: 20 } }, saveError: null,
  });
  expect(store.isLayoutEditable(workspace)).toBe(true);
  expect(revision).toBe(4);
});

it.each(['initial', 'refresh', 'next page'])('recovers the requested %s snapshot after a GET body timeout', async path => {
  if (path !== 'initial') await store.load(workspace);
  interruptNext(stall);
  const request = path === 'next page' ? store.nextPage(workspace) : store.refresh(workspace);
  await headers.promise;
  await vi.advanceTimersByTimeAsync(15_000);
  await request;
  const record = store.recordFor(workspace)!;
  expect(record.loadState).toBe('error');
  expect(record.error).toContain('超时');
  expect(store.isLayoutEditable(workspace)).toBe(false);
  expect(record.failedLoad).not.toBeNull();
  await store.load(workspace, record.failedLoad!);
  expect(record.loadState).toBe('ready');
  expect(record.page?.cursor).toBe(path === 'next page' ? 'wa1:next' : null);
  expect(store.isLayoutEditable(workspace)).toBe(path !== 'next page');
});

it.each(['disconnect', 'invalid JSON', 'invalid schema'])('keeps a committed PUT unconfirmed after %s', async fault => {
  await store.load(workspace);
  store.setAssetPosition(workspace, 'a', 60, 60);
  interruptNext(response => {
    if (fault === 'disconnect') response.destroy();
    else response.end(fault === 'invalid JSON' ? '{' : '{}');
  });
  await store.saveLayout(workspace);
  expect(revision).toBe(4);
  expect(store.recordFor(workspace)).toMatchObject({
    dirty: true, saving: false, layoutRevision: 3, positions: { a: { x: 60 } },
    saveError: { kind: 'retry', message: expect.stringContaining('尚未确认') },
  });
  await store.saveLayout(workspace);
  expect(writes.map(body => body.expected_revision)).toEqual([3, 3]);
  expect(store.recordFor(workspace)!.saveError?.kind).toBe('conflict');
  expect(revision).toBe(4);
});

it('keeps a 403 read-only after a successful snapshot read', async () => {
  await store.load(workspace);
  forbidden = true;
  store.setAssetPosition(workspace, 'a', 20, 20);
  await store.saveLayout(workspace);
  await store.refresh(workspace);
  expect(store.recordFor(workspace)).toMatchObject({ loadState: 'ready', saveError: { kind: 'forbidden' } });
  expect(store.isLayoutEditable(workspace)).toBe(false);
  store.setAssetPosition(workspace, 'a', 30, 30);
  await store.saveLayout(workspace);
  expect(writes).toHaveLength(1);
  expect(revision).toBe(3);
});

it('drains newer edits only after receiving the successful PUT revision', async () => {
  await store.load(workspace);
  store.setAssetPosition(workspace, 'a', 20, 20);
  const saving = store.saveLayout(workspace);
  store.setAssetPosition(workspace, 'a', 30, 30);
  await saving;
  const drained = deferred<void>();
  const unsubscribe = store.$subscribe((_mutation, state) => {
    if (!state.byWorkspace[workspace].dirty) drained.resolve();
  });
  await vi.advanceTimersByTimeAsync(0);
  await drained.promise;
  unsubscribe();
  expect(writes.map(body => [body.expected_revision, body.positions[0].x])).toEqual([[3, 20], [4, 30]]);
  expect(store.recordFor(workspace)).toMatchObject({ layoutRevision: 5, dirty: false });
  expect(revision).toBe(5);
});

it('preserves caller cancellation while reading an HTTP body', async () => {
  const caller = new AbortController();
  interruptNext(stall);
  const pending = fetchWorkspaceTopology(workspace, {}, caller.signal);
  await headers.promise;
  const reason = new DOMException('Released', 'AbortError');
  caller.abort(reason);
  await expect(pending).rejects.toBe(reason);
});

it.each(['workspace', 'session'])('isolates delayed HTTP body completion after %s replacement', async lifetime => {
  let finish!: () => void;
  interruptNext(response => {
    stall(response);
    finish = () => response.end(JSON.stringify(snapshot([asset('old')])).slice(1));
  });
  const pending = store.load(workspace);
  await headers.promise;
  if (lifetime === 'workspace') {
    store.releaseWorkspace(workspace);
    await store.load('ws-b');
    store.releaseWorkspace('ws-b');
  } else {
    useAuthStore().expireFromWebSocket();
    authenticate();
  }
  await store.load(workspace);
  finish();
  await pending;
  expect(store.recordFor(workspace)).toMatchObject({
    loadState: 'ready', layoutRevision: 3, error: null, assets: [{ asset_id: 'a' }],
  });
});
