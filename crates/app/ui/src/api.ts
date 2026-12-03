let localToken = "";
let credentialVersion = 0;
let onUnauthorized: (() => void) | undefined;

export function setLocalToken(value: string): void {
  if (value !== localToken) credentialVersion += 1;
  localToken = value;
}

export function setUnauthorizedHandler(handler: () => void): void {
  onUnauthorized = handler;
}

export interface RequestOptions {
  revision?: number;
}

export async function request<T = unknown>(
  path: string,
  method = "GET",
  body?: unknown,
  opts?: RequestOptions,
): Promise<T> {
  const version = credentialVersion;
  const response = await fetch(path, {
    method,
    headers: {
      ...(body === undefined ? {} : { "content-type": "application/json" }),
      ...(localToken ? { authorization: `Bearer ${localToken}` } : {}),
      ...(opts?.revision !== undefined ? { "If-Match": String(opts.revision) } : {}),
    },
    body: body === undefined ? undefined : JSON.stringify(body),
    credentials: "same-origin",
  });
  const text = await response.text();
  let payload: T & { error?: { message?: string } };
  try {
    payload = JSON.parse(text) as T & { error?: { message?: string } };
  } catch {
    payload = text as T & { error?: { message?: string } };
  }
  if (!response.ok) {
    if (response.status === 401 && version === credentialVersion) onUnauthorized?.();
    const message = (payload as { error?: { message?: string } })?.error?.message
      ?? `Request failed (HTTP ${response.status}).`;
    throw new Error(message);
  }
  return payload;
}

export const get = <T = unknown>(path: string, opts?: RequestOptions) =>
  request<T>(path, "GET", undefined, opts);
export const post = <T = unknown>(path: string, body?: unknown, opts?: RequestOptions) =>
  request<T>(path, "POST", body, opts);
export const put = <T = unknown>(path: string, body?: unknown, opts?: RequestOptions) =>
  request<T>(path, "PUT", body, opts);
export const del = <T = unknown>(path: string, opts?: RequestOptions) =>
  request<T>(path, "DELETE", undefined, opts);

export async function openExternal(url: string): Promise<void> {
  try {
    const parsed = new URL(url);
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return;
    window.open(parsed.href, "_blank", "noopener,noreferrer");
  } catch {
    // Ignore invalid external URLs.
  }
}
