# Share link vectors opened with the WebCrypto of Node 26 (own measurement)

- Date: 2026-12-25.
- Platform: Windows 11 Pro 10.0.26300, Node v26.15.1 with OpenSSL 3.5.10. Not a browser.
- Input: `crates/hangar-drive-crypto/testdata/vectors.json` of Hangar Drive 0.3.5 in development
  (parts bound to the SHA-256 of their sealed head), one run of each script.

## Which ciphers `crypto.subtle` has

`node probe.mjs`:

```js
const c=crypto.subtle; console.log('node',process.version,'openssl',process.versions.openssl);
for (const name of ['AES-GCM','ChaCha20-Poly1305','XChaCha20-Poly1305']) {
  try { const k=await c.generateKey(name==='AES-GCM'?{name,length:256}:{name},false,['encrypt','decrypt']);
    const e=await c.encrypt({name,iv:new Uint8Array(name[0]==='X'?24:12)},k,new Uint8Array(3)); console.log(name,'works,',e.byteLength,'bytes for 3'); }
  catch(e){ console.log(name,e.name+':',e.message); } }
```

```
node v26.15.1 openssl 3.5.10
AES-GCM works, 19 bytes for 3
ChaCha20-Poly1305 works, 19 bytes for 3
XChaCha20-Poly1305 NotSupportedError: Unrecognized algorithm name
```

## The vectors

`node open.mjs crates/hangar-drive-crypto/testdata/vectors.json`. It reads the secret from
`share.link`, derives with HKDF, opens both heads and the short part, and tries the short part under
the head of the long file.

```js
import fs from 'fs';
const v=JSON.parse(fs.readFileSync(process.argv[2],'utf8')),c=crypto.subtle,B=Buffer;
const u32=n=>{const l=B.alloc(4);l.writeUInt32BE(n);return l};
const f=b=>{b=B.from(b);return B.concat([u32(b.length),b])};
const S=B.from(v['share.link'].split('#')[1].slice(1),'base64url'),L='hangar-drive/v1/';
const ik=await c.importKey('raw',S,'HKDF',false,['deriveBits']);
const d=async(l,n)=>B.from(await c.deriveBits({name:'HKDF',hash:'SHA-256',salt:new Uint8Array(),info:B.concat([f(L+l),f([1])])},ik,n*8));
const id=await d('share-id',16);
const open=async(k,b,aad)=>B.from(await c.decrypt({name:'AES-GCM',iv:b.subarray(0,12),additionalData:aad},await c.importKey('raw',k,'AES-GCM',false,['decrypt']),b.subarray(12)));
const hx=n=>B.from(v[n],'hex');
const head=async n=>{const h=await open(await d('share-head-key',32),hx(n),B.concat([f(L+'share-head'),f([1]),f(id)]));return [h.readBigUInt64BE(0),h.readUInt32BE(8),h.subarray(14,14+h.readUInt16BE(12)).toString()]};
console.log('id',id.toString('hex')===v['share.id'],await head('share.head'),await head('share.short_head'));
const part=async h=>open(await d('share-part-key',32),hx('share.part'),B.concat([f(L+'share-part'),f([1]),f(id),f(u32(0)),f(u32(1)),f(B.from(await c.digest('SHA-256',hx(h))))]));
console.log('part',JSON.stringify((await part('share.short_head')).toString('latin1')));
console.log('other head',await part('share.head').then(()=>'OPENED',()=>'refused'));
```

```
id true [ 4194305n, 2, 'café.txt' ] [ 9n, 1, 'café.txt' ]
part "123456789\u0000"
other head refused
```
