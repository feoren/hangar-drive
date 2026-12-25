# WebCrypto in browsers: algorithms and secure context (documentation excerpts)

Retrieved 2026-12-25. Quotes are verbatim, everything else is a note.

## MDN, "SubtleCrypto: encrypt() method"

<https://developer.mozilla.org/en-US/docs/Web/API/SubtleCrypto/encrypt>, last modified 2026-09-14.
Quoted from its Markdown source in `mdn/content`.

>     - To use [RSA-OAEP](#rsa-oaep), pass an {{domxref("RsaOaepParams")}} object.
>     - To use [AES-CTR](#aes-ctr), pass an {{domxref("AesCtrParams")}} object.
>     - To use [AES-CBC](#aes-cbc), pass an {{domxref("AesCbcParams")}} object.
>     - To use [AES-GCM](#aes-gcm), pass an {{domxref("AesGcmParams")}} object.
> The Web Crypto API provides four algorithms that support the `encrypt()` and `decrypt()` operations.

Availability box: "Widely available. This feature is well established and works across many devices
and browser versions. It's been available across browsers since January 2020." The page does not
mention ChaCha20-Poly1305.

## MDN, "Crypto: subtle property"

<https://developer.mozilla.org/en-US/docs/Web/API/Crypto/subtle>, last modified 2026-10-10.

> Secure context: This feature is available only in secure contexts (HTTPS), in some or all
> supporting browsers.

## MDN, "Secure contexts"

<https://developer.mozilla.org/en-US/docs/Web/Security/Defenses/Secure_Contexts>, quoted from its
Markdown source in `mdn/content`.

> Top-level documents provide a secure context when their URL is a [potentially trustworthy URL](#potentially_trustworthy_urls).
> An origin is potentially trustworthy if has:
> - A scheme of `https`, `wss`, or `file`.
> - A host value of `127.0.0.0/8` or `::1/128`
> - A host value of `localhost` or `localhost.`
> - A host value ending with `.localhost` or `.localhost.`
> - A scheme that the browser considers to be authenticated

## W3C, "Web Cryptography Level 2", Working Draft of 2026-12-21

<https://www.w3.org/TR/webcrypto-2/>

- `Crypto`: `[SecureContext] readonly attribute SubtleCrypto subtle;`
- `[SecureContext, Exposed=(Window,Worker)] interface SubtleCrypto`
- Chapters exist for AES-GCM and for HKDF. A text search for "chacha20" in the whole document finds
  nothing.

## WICG, "Modern Algorithms in the Web Cryptography API", 2026-12-21

<https://wicg.github.io/webcrypto-modern-algos/>. A Draft Community Group Report that "is not a W3C
Standard nor is it on the W3C Standards Track". It defines ChaCha20-Poly1305 (RFC 8439). A text
search for "xchacha20" in the whole document finds nothing.
