import { get } from "svelte/store";
import { authHeader } from "./store";

class ApiError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "ApiError";
  }
}

export async function api(url: string, method = "GET", body: any = null) {
  const res = await apiFetch(url, {
    method,
    headers: { "Content-Type": "application/json" },
    body: body ? JSON.stringify(body) : undefined,
  });

  if (!res.ok) {
    const text = await res.text();
    throw new ApiError(text);
  }

  const text = await res.text();
  return text ? JSON.parse(text) : null;
}

/** Fetches with the saved Basic credentials (sign-in sessions use cookies). */
export async function apiFetch(url: string, init: RequestInit = {}) {
  const headers = new Headers(init.headers);
  const auth = get(authHeader);
  if (auth) {
    headers.set("Authorization", auth);
  }

  const res = await fetch(url, { ...init, headers });

  if (res.status === 401) {
    window.dispatchEvent(new CustomEvent("unauthorized"));
    throw new ApiError("Unauthorized");
  }
  return res;
}
