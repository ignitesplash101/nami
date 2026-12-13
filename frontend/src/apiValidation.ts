/** Runtime boundary validation & normalization helpers for JSON API responses.
 * TypeScript `as T` assertions disappear at runtime; every list/object boundary
 * passes through these lightweight guards so malformed payloads produce a clean,
 * recoverable error instead of an uncaught render crash (`is not iterable`). */
import type { TagDefinition } from "./types";

export class ApiMalformedPayloadError extends Error {
  readonly status: number = 502;
  readonly detail: string;
  readonly requestId: string | null = null;
  readonly kind = "unavailable" as const;
  readonly endpoint: string;

  constructor(endpoint: string, detail: string) {
    const msg = `Unexpected response from ${endpoint}: ${detail}`;
    super(msg);
    this.name = "ApiMalformedPayloadError";
    this.detail = msg;
    this.endpoint = endpoint;
  }
}

export function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

export function expectRecord<T extends Record<string, unknown>>(
  raw: unknown,
  endpoint: string
): T {
  if (!isPlainRecord(raw)) {
    throw new ApiMalformedPayloadError(
      endpoint,
      `expected JSON object, received ${raw === null ? "null" : Array.isArray(raw) ? "array" : typeof raw}.`
    );
  }
  return raw as T;
}

export function expectArray<T>(raw: unknown, endpoint: string): T[] {
  if (!Array.isArray(raw)) {
    throw new ApiMalformedPayloadError(
      endpoint,
      `expected JSON array, received ${raw === null ? "null" : typeof raw}.`
    );
  }
  return raw as T[];
}

/** Accept either a bare JSON array `T[]` or an envelope `{ [key]: T[] }`,
 * rejecting null, primitives, or envelopes where `[key]` is present and not an array. */
export function expectArrayOrEnvelope<T>(
  raw: unknown,
  key: string,
  endpoint: string
): T[] {
  if (Array.isArray(raw)) {
    return raw as T[];
  }
  if (isPlainRecord(raw)) {
    const inner = raw[key];
    if (Array.isArray(inner)) {
      return inner as T[];
    }
    throw new ApiMalformedPayloadError(
      endpoint,
      `expected "${key}" array inside response object, received ${inner === null ? "null" : typeof inner}.`
    );
  }
  throw new ApiMalformedPayloadError(
    endpoint,
    `expected array or { ${key}: [] } object, received ${raw === null ? "null" : typeof raw}.`
  );
}

export interface NormalizedTagsPayload {
  tags: TagDefinition[];
  categories: string[];
}

const DEFAULT_TAG_CATEGORIES = [
  "owner",
  "account",
  "geography",
  "tax_treatment",
  "theme",
  "strategy",
  "liquidity",
  "risk",
  "metadata",
  "custom"
];

/** Validate and normalize `GET /api/tags` (`{ tags, categories }` or legacy `TagDefinition[]`)
 * while preserving `categories` and rejecting malformed payloads cleanly. */
export function expectTagsPayload(raw: unknown, endpoint = "/api/tags"): NormalizedTagsPayload {
  if (Array.isArray(raw)) {
    const valid = raw.every((item) => isPlainRecord(item) && typeof item.name === "string");
    if (!valid) {
      throw new ApiMalformedPayloadError(endpoint, "tag array contains invalid entry.");
    }
    return {
      tags: raw as TagDefinition[],
      categories: [...DEFAULT_TAG_CATEGORIES]
    };
  }
  if (isPlainRecord(raw)) {
    if (!Array.isArray(raw.tags)) {
      throw new ApiMalformedPayloadError(
        endpoint,
        `expected "tags" array in response, received ${raw.tags === null ? "null" : typeof raw.tags}.`
      );
    }
    const validTags = raw.tags.every(
      (item) => isPlainRecord(item) && typeof item.name === "string"
    );
    if (!validTags) {
      throw new ApiMalformedPayloadError(endpoint, "tags payload contains malformed tag item.");
    }
    if (raw.categories !== undefined && !Array.isArray(raw.categories)) {
      throw new ApiMalformedPayloadError(
        endpoint,
        `expected "categories" array in response, received ${typeof raw.categories}.`
      );
    }
    const categories = Array.isArray(raw.categories)
      ? raw.categories.filter((c): c is string => typeof c === "string" && c.trim().length > 0)
      : [...DEFAULT_TAG_CATEGORIES];
    return {
      tags: raw.tags as TagDefinition[],
      categories: categories.length > 0 ? categories : [...DEFAULT_TAG_CATEGORIES]
    };
  }
  throw new ApiMalformedPayloadError(
    endpoint,
    `expected { tags, categories } object or array, received ${raw === null ? "null" : typeof raw}.`
  );
}

/** Safely parse a fetch Response body as JSON, converting invalid JSON into `ApiMalformedPayloadError`. */
export async function readValidatedJson(response: Response, endpoint: string): Promise<unknown> {
  try {
    return await response.json();
  } catch {
    throw new ApiMalformedPayloadError(endpoint, "response body was not valid JSON.");
  }
}
