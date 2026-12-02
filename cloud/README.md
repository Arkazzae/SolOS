# Sol cloud

A Cloudflare Worker that stores a Sol console's saves and backups in an R2 bucket on the console owner's
own account. Nobody else sees them, and the free R2 plan holds 10 GB. The protocol, the data layout on the
console and the conflict rules are in [docs/cloud.md](../docs/cloud.md).

## Deploy with one click

[![Deploy to Cloudflare](https://deploy.workers.cloudflare.com/button)](https://deploy.workers.cloudflare.com/?url=https://github.com/Arkazzae/SolOS/tree/main/cloud)

The button creates the Worker `sol-cloud` and the bucket `sol-saves`, asks for a token (`SOL_TOKEN`, at
least 16 characters, e.g. from `openssl rand -hex 24`) and sets up automatic deployment from the repository.

The button first copies the repository to the GitHub account of whoever clicks it, so that copy holds all
of Sol OS and not just this Worker. A clone with only `cloud/` deploys the same Worker from a smaller
copy; deploying from a terminal, below, needs no copy at all.

## Deploy from a terminal

Works today, from a Cloudflare account logged in through the browser:

```sh
cd cloud
npm ci
npx wrangler login
npx wrangler deploy               # also creates the bucket sol-saves
npx wrangler secret put SOL_TOKEN # paste the token
```

The Worker's address (`https://sol-cloud.ACCOUNT.workers.dev`) shows a page confirming that the cloud works
and what to enter on the console.

On a domain of your own, one whose zone is on the same Cloudflare account:

```sh
npx wrangler deploy --domain sol.example.com
```

The name works on Cloudflare's edge at once; its DNS record can take some minutes to appear.

## Updating

The Worker and the consoles speak API v2 (a profile's saves are kept under its key, see
[docs/cloud.md](../docs/cloud.md)). Deploy `cloud/` again with the same commands, then update the consoles: a
console that still speaks API v1 gets a 410, and one that finds no v2 says the Worker is older than it is. The
saves of API v1 stay in the bucket under `head/` and `data/` and are never read. To get the room back, empty those
two folders (Cloudflare dashboard, R2, `sol-saves`) before the updated consoles sync for the first time; they send
what is on their cards again. After that the folders hold API v2's saves, and nothing in them is old.

## Link the console

The goal is the console's WebUI: Console tab, Cloudflare, address and token. Today, over SSH on the console:

```sh
sold cloud link https://sol-cloud.ACCOUNT.workers.dev TOKEN
sold cloud sync
```

## Development

```sh
npm test                      # Worker tests in workerd, with a local R2
test/sync.sh                  # two consoles running the real sold against wrangler dev (builds sold with cargo)
SOLD=/path/to/sold test/sync.sh   # the same with a sold built elsewhere, with no cargo
npx wrangler dev --var SOL_TOKEN:any-token-of-16-chars
npm run check                 # types
npm run types                 # after changing wrangler.jsonc
```

`VERSIONS_KEPT` and `BACKUPS_KEPT` in `wrangler.jsonc` set how many versions of a save and how many backups
are kept. A save's head keeps its versions in its object's custom metadata, which R2 limits to 8,192 bytes
([R2 limits](https://developers.cloudflare.com/r2/platform/limits/)); that holds some forty versions, so
`VERSIONS_KEPT` has to stay below it. The Worker accepts up to 100 MB in one request (the Cloudflare limit on
the free plan), which is also the largest a single backup can be.
