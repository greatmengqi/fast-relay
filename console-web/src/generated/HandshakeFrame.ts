// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { HandshakeMode } from "./HandshakeMode";

/**
 * Plaintext handshake frames exchanged over a splice.
 */
export type HandshakeFrame = { "type": "client_hello", 
/**
 * Handshake version, must equal [`E2EE_VERSION`].
 */
version: number, 
/**
 * Splice identifier this handshake is bound to.
 */
splice_id: string, 
/**
 * Hex-encoded Noise XX handshake message.
 */
public_key: string, 
/**
 * Requested data-plane framing mode (missing means legacy `raw`).
 */
mode: HandshakeMode, } | { "type": "server_hello", 
/**
 * Handshake version, must equal [`E2EE_VERSION`].
 */
version: number, 
/**
 * Splice identifier this handshake is bound to.
 */
splice_id: string, 
/**
 * Hex-encoded Noise XX handshake message.
 */
public_key: string, 
/**
 * Selected data-plane framing mode (missing means legacy `raw`).
 */
mode: HandshakeMode, } | { "type": "client_finish", 
/**
 * Handshake version, must equal [`E2EE_VERSION`].
 */
version: number, 
/**
 * Splice identifier this handshake is bound to.
 */
splice_id: string, 
/**
 * Hex-encoded Noise XX handshake message.
 */
public_key: string, 
/**
 * Selected data-plane framing mode (missing means legacy `raw`).
 */
mode: HandshakeMode, };
