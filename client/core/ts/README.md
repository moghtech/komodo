# Komodo

_A system to build and deploy software across many servers_. [https://komo.do](https://komo.do)

```sh
npm install komodo_client
```

```ts
import { KomodoClient, Types } from "komodo_client";

const komodo = KomodoClient("https://demo.komo.do", {
  type: "api-key",
  params: {
    key: "your_key",
    secret: "your secret",
  },
});

// Inferred as Types.StackListItem[]
const stacks = await komodo.read("ListStacks", {});

// Inferred as Types.Stack
const stack = await komodo.read("GetStack", {
  stack: stacks[0].name,
});
```

With a signing key instead, every request is signed (WebCrypto: Node 22 or later, Deno, Bun) and the key itself is never sent. Where the runtime's WebCrypto has ML-DSA-65 (eg. Node 24.7 or later built with OpenSSL 3.5 or later, Deno 2.9), each request is signed with both the Ed25519 key and the post-quantum key derived from it, otherwise with the Ed25519 key alone, which Komodo refuses for a key [enrolled](https://komo.do/docs/setup/advanced#post-quantum-signatures) with its post-quantum key:

```ts
const komodo = KomodoClient("https://demo.komo.do", {
  type: "signing-key",
  params: { privateKey: process.env.KOMODO_SIGNING_KEY },
});
```
