---
title: WebCrypto in browsers (MDN, W3C, WICG)
type: source
tags: [webcrypto, browser, aes-gcm, chacha20-poly1305, secure-context, share-links]
sources: []
raw: raw/2026-12-25-webcrypto-browser-docs.md
url: https://www.w3.org/TR/webcrypto-2/
retrieved: 2026-12-25
created: 2026-12-25
updated: 2026-12-25
---

# WebCrypto in browsers (MDN, W3C, WICG)

Excerpts on which ciphers a page can use without crypto code of its own, and where.

## Key points

- **AES-GCM is the only AEAD of the standard.** `encrypt()` and `decrypt()` know RSA-OAEP, AES-CTR,
  AES-CBC and AES-GCM; MDN calls them available across browsers since January 2020. HKDF has its own
  chapter in the W3C draft.
- **ChaCha20-Poly1305 is a proposal** of the WICG, outside the W3C standards track. The W3C draft of
  2026-12-21 does not contain it. XChaCha20-Poly1305 is in neither.
- **Only in a secure context:** `crypto.subtle` is marked `[SecureContext]`. HTTPS counts, and so do
  `localhost` and `127.0.0.0/8`; plain HTTP to any other host does not.

## Significance for Hangar Drive

Share links use AES-256-GCM and exist only for `https` or the local machine ([[0001-foundation]],
amendment "share links, format and protocol"). That a runtime offers more (Node 26 has
ChaCha20-Poly1305, [[webcrypto-share-vectors-measurement]]) says nothing about browsers.
