---
title: Share link vectors in the WebCrypto of Node 26 (measurement)
type: source
tags: [webcrypto, share-links, aes-gcm, hkdf, node, measurement]
sources: []
raw: raw/2026-12-25-webcrypto-share-vectors-measurement.md
url:
retrieved: 2026-12-25
created: 2026-12-25
updated: 2026-12-25
---

# Share link vectors in the WebCrypto of Node 26 (measurement)

Own measurement on Windows 11 with Node 26.15.1: can the API a browser page uses open what the crypto
crate sealed? Input are the fixed vectors in `crates/hangar-drive-crypto/testdata/vectors.json`.

## Key points

- **Yes.** The share ID derived from the link matches, both heads and the short part open, and the
  padding is the one zero byte expected.
- **The binding holds:** the same part under the head of another file is refused.
- **Node has more than the standard:** ChaCha20-Poly1305 works there, XChaCha20-Poly1305 does not.

## Significance for Hangar Drive

The format of share links ([[0001-foundation]], amendment "share links, format and protocol") needs
no crypto code of our own in the page. The second part of the long file is not covered, because its
vector is only a hash.

> [!question] Unverified
> Real browsers. A permanent test comes with the page.
