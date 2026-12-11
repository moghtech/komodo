# Komodo UI

Komodo UI uses NPM + Vite + React + Mantine UI

## Setup Dev Environment

The UI depends on the local package `komodo_client` located at `/client/core/ts`.
It is declared as `"komodo_client": "file:../client/core/ts"`, so `npm install`
symlinks it — but it must be built first, since the UI consumes its `dist`.

The following command should setup everything up (run with /ui as working directory):

```sh
cd ../client/core/ts && npm install && npm run build && \
cd ../../../ui && npm install
```

You can make a new file `.env.development` (gitignored) which holds:
```sh
VITE_KOMODO_HOST=https://demo.komo.do
```
You can point it to any Komodo host you like, including the demo.
Only the dev server (`npm run dev`) reads it: a build (`npm run build`)
always talks to the Core serving it.

Now you can start the dev ui server:
```sh
npm run dev
```

## Tests

```sh
npm test
```

runs the node tests (`src/**/*.test.mjs`, `fix_public_client.test.mjs`,
which checks the bundled client under `public/client`: `runfile gen-client`
builds `client/core/ts` and `fix_public_client.mjs` bundles it with
`mogh_auth_client` compiled in and that package's declarations served
beside it, for the Actions Core serves it to)
of the UI's pure modules: the log html, socket batching, filters,
links, timezones, ... Node strips the types of the `.ts` modules they
load, which have no `@/` imports for that reason. There is no browser
test suite.

## Notes

### `react-xtermjs` peer override

`react-xtermjs` (1.0.12, latest) still declares a peer dependency on
`@xterm/xterm@^5.5.0` while we run `@xterm/xterm` 6. Yarn 1 ignored that
mismatch silently; npm enforces it and refuses to install. The `overrides`
block in `package.json` pins the peer to our own version instead:

```json
"overrides": {
  "react-xtermjs": {
    "@xterm/xterm": "$@xterm/xterm"
  }
}
```

Remove it once `react-xtermjs` publishes a release that peers on xterm 6.
