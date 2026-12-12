import { vi } from 'vitest';

export function jsonResponse(body: unknown, status = 200): Response {
  if (status === 204) return new Response(null, { status });
  return Response.json(body, { status });
}

export function errorResponse(status: number, code: string, message = code): Response {
  return jsonResponse({ error: { code, message, fields: {}, request_id: 'request-1' } }, status);
}

export function stubFetch(body: unknown, status = 200) {
  // A response body can only be consumed once.
  const fetchMock = vi.fn().mockImplementation(async () => jsonResponse(body, status));
  vi.stubGlobal('fetch', fetchMock);
  return fetchMock;
}
