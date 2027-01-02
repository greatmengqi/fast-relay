// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { JwkView } from "./JwkView";

/**
 * Response body of `GET /v1/jwks.json`.
 */
export type JwksView = { 
/**
 * Published public keys: the signing key first, then keys still accepted.
 */
keys: Array<JwkView>, };
