# Building the web client

ReiClaw uses one React client for desktop and phone. The client talks to the
Gateway over same-origin HTTP and WebSocket routes. Its source and npm lockfile
are self-contained in `web/`.

## Private standalone client

Run `npm ci && npm run build:client` in `web/` on a build machine. Publish only
`client-dist/` on a dedicated private HTTPS origin. This build checks
`/health` for required pairing before opening chat, including on a returning
device. It hides host reload controls. The existing `npm run build` still emits
`dist/` for Gateway hosting. Both builds use the same chat and approval code.

Keep `rei gateway` on loopback with `gateway.require_pairing = true`. For
off-site access, use the host's existing [private network](../ops/network-deployment.md#option-2-host-managed-tunnel-or-vpn).
The phone must be able to reach the private address and trust its certificate
on cellular data. No public listener, tunnel or DNS record is created by this
build. Keep a separate [operator credential](../gateway/api.md) on the owner
host. Ordinary device pairing does not issue that credential.

### Example for Apache HTTP Server

The [private client include](../../../../web/deploy/private-client.conf) is for
Apache 2.4.47 or later with TLS, alias, authz_host, headers, mime, rewrite,
proxy and proxy_http. Adapt these example addresses and paths to a dedicated
VPN listener. Avoid wildcard listeners and inherited catch-all proxy rules.

```apache
Define ReiClientDir "/srv/rei/client-dist"
Define ReiGatewayPort 42617
Define ReiClientIPs "10.42.0.2 10.42.0.3"
Listen 10.42.0.1:443
<VirtualHost 10.42.0.1:443>
    ServerName rei.internal.example
    SSLEngine on
    SSLCertificateFile /etc/rei/fullchain.pem
    SSLCertificateKeyFile /etc/rei/private-key.pem
    Include /etc/rei/private-client.conf
</VirtualHost>
```

Use a dedicated origin at `/` with no Gateway path prefix for this example.
The server maps `/_app/` to the build output and serves `index.html` only on
client routes. It forwards `/api/`, `/health`, `/pair/code` and the `/ws/chat`
upgrade. Keep SSE unbuffered. Forward the WebSocket subprotocols and exclude
authentication headers, subprotocols, query strings and request bodies from
logs. The host sees the proxy as a loopback peer. Keep `/admin/` inaccessible
and set `gateway.trust_forwarded_headers = true` only with the loopback bind
and this proxy stripping incoming forwarded addresses.

### Check a rollout

1. Run `httpd -t` for the intended configuration. Verify the private HTTPS
   origin serves the client even with no Gateway frontend assets. Check
   `/health` for `require_pairing: true`, `/api/status` for 401 before pairing,
   `/admin/reload` for 403 and a missing static file for 404.
2. On the Gateway host, run `rei gateway get-paircode --new`. Specify
   `--port` for a non-default **Gateway** port. Pair each device separately.
   Send a message, reload the chat URL and check that the same turn resumes.
3. Repeat on cellular data with the private connection enabled. Disconnect
   that connection and check that the private site becomes unreachable.

For rollback, restore the previous client directory and virtual host. Pairing
is maintained by the Gateway and scoped to the browser origin. Revoke a retired
installation from the device list. Keep the current Gateway-hosted client
available until both desktop and real-phone replacement checks pass.

## Install on a phone

Open the private HTTPS site on the phone. In Safari on iPhone, use Share
and choose **Add to Home Screen**. On Android, use the browser menu and
choose **Add to Home Screen** or **Install app**. Open ReiClaw from its icon
and pair there. The installed app may have separate browser storage. If it
asks for a code, issue a fresh one on the Gateway host. Never copy another
device's token. Each pairing appears separately in **Pairing**.

Fresh phone visits to the root and launches from the installed icon open
the last enabled chat on this browser, or the sole enabled agent. With
several choices and no match, select an agent. A desktop browser still opens
the dashboard. The phone menu keeps the dashboard and settings accessible.

Use the phone keyboard for typing or system dictation. Return inserts a
line break. Tap **Send** to submit the edited draft. The camera button asks
the system file picker for a photo when supported. The paperclip accepts
existing files. Both use the same session-scoped upload and file limits
(2 MiB per supported image, 64 KiB per supported text file). No microphone
or live camera stream is requested by the page.

The browser requests `GET /api/sessions/{id}/messages?view=chat`. For
paired messages with a verified original caption, the Gateway returns
that caption and `has_attachments: true` instead of embedding file data in
the bubble. A caption can be empty. Older rows without a matching original
and requests without the chat view retain the stored content. The model's
input and the stored transcript stay intact.

Tap the chat title to switch agents. Open chats stay connected while the
workspace is open. An in-page reminder points to a different chat that
needs approval or has new activity. Open it to see the actual request or
reply. The reminder cannot approve anything. Use **Stop** to cancel the
current turn, or send updated instructions while the turn accepts them.

In **Automations**, expand **Reminders** on a scheduled job with announcement
delivery. Keep that panel visible to check for new receipts every 45 seconds.
Returning to the tab triggers a check. Only receipts for that job, bridge
and recipient appear. A completed run can still have a queued reminder.
Only delivery through a configured Gateway bridge creates these receipts.

An authorized operator can snooze a queued reminder for 15 minutes if it
will still be valid, dismiss a message, or mute and unmute that job's
reminders. Dismissal clears the message in the delivery queue. It cannot
recall a message already sent. These actions leave the schedule unchanged.
If a reply is lost, **Retry action** sends the same request while the panel
stays open. If access is denied, pairing still works for chat. The device
needs separate operator authorization on a Gateway with operator tokens.
Neither the panel nor the chat banner sends background notifications.

Both builds provide `_app/manifest.webmanifest`, icons and `_app/sw.js`.
The worker response needs `Service-Worker-Allowed` set to the installation
directory with a trailing slash. The Gateway sets it for its configured
prefix. The example virtual host sets it to `/` on a dedicated origin.
Revalidate these files on deploy. Check the installed launch opens
`agent` under that directory and that the pairing page lists the device.

After the first online visit, disconnect the site and reopen chat.
The worker provides a local retry page for navigation failures. Reconnect
and tap **Try again**. The worker stores no API responses, chat history,
attachments or credentials, and queues no sends or approval decisions.
This does not change existing browser storage for pairing and chat.
There is no push subscription or delivery while the app is closed.

For rollback, restore the previous build. A registered worker can outlive
that build. Unregister it in the browser's site settings or clear this
origin's site data and pair again. Revoke unused pairings on the host.

## Quickstart

<div class="os-tabs-src">

#### sh

```sh
cargo web build         # production bundle into web/dist/
cargo web dev           # vite dev server with HMR
cargo web check         # typecheck only (tsc -b)
cargo web install       # npm install in web/
```

</div>

`cargo web` is an alias for `cargo run -p xtask --bin web --` (defined in the cargo config). Every subcommand auto-runs `npm install` if `web/node_modules/` is missing.

## Editing flow

1. Change a gateway handler in `crates/zeroclaw-gateway/`.
2. Update the matching types and calls in `web/src/lib/api.ts` and `web/src/types/api.ts`.
3. Run `cargo web check` to typecheck the dashboard.
4. `cargo web build` for the final bundle into `web/dist/` (gitignored).

## CI and release builds

`scripts/dev/pre-push.sh --web` and CI's Policy and Web job run the same web
checks. They install dependencies with `npm ci`, run Biome lint and format
checks with `npm run check`, run the permissions, review, chat (including PWA),
and monitor regressions, then typecheck and build both the gateway dashboard
and the standalone client. Locally in `web/`, run `npm run format` to auto-fix
formatting, `npm run format:check` to verify formatting only, `npm run lint`
for strict lint and React Hook checks, or `npm run check` for the full CI
check. Rust lint/build/test jobs use a `web/dist/.gitkeep` placeholder so the
gateway crate compiles without the bundle. Producing a release artifact that
includes the dashboard is a separate step:

<div class="os-tabs-src">

#### sh

```sh
cargo web build
cargo build --release --features gateway
```

</div>

The gateway loads `web/dist/` from the filesystem at runtime via `static_files.rs`, so the Rust compile and the web build are decoupled. Ship the populated `web/dist/` alongside the binary for installs that should serve the dashboard.

## Required tools

| Tool   | Install                                |
| ------ | -------------------------------------- |
| `npm`  | <https://nodejs.org/> or `nvm install && nvm use` from the repo root |
| `cargo`| <https://rustup.rs>                    |

The repo root `.nvmrc` pins the Node major version used by release web builds.
Use it for local dashboard work so `npm install`, `cargo web check`, and
manual release builds all run against the same Node line.

`cargo web` fails fast with an install hint if `npm` is missing.

## Supported browsers (minimum)

The dashboard targets evergreen browsers with support for both `color-mix()`
and `structuredClone()`.

- Chrome 111+
- Edge 111+
- Firefox 113+
- Safari 16.2+

## Owner review on a phone-sized screen

The `/review` page uses the existing operator-only review, Soul and User Model
APIs. An owner-only read verifies access. With a missing or unrecognized
credential (HTTP 401), the page checks `/health` and offers code entry only
when device pairing is enabled. On a legacy gateway, paired credentials can
still authorize review. Existing operator credentials work with pairing disabled.

With [separate operator credentials](../gateway/api.md#operator-credentials-and-migration),
a paired device receives HTTP 403. The page clears owner data, preserves chat
pairing and offers a read-only **Refresh**. Pairing again cannot grant operator
access. Use an authorized operator session for review. Keep its credential off
ordinary devices.

The inbox separates unapplied candidates from reflection receipts. Accept and
reword use the candidate's existing authority path; limiting a User Model
global candidate binds it to the entered session. Existing session candidates
can only retain their original session; agent/channel candidates do not offer
that action. Dismissal applies no candidate.
A rejected User Model candidate can be narrowed once from its review history.
Soul proposals have no generic scope-narrowing action. Stale Soul proposals
show the backend reason and offer dismissal instead of another acceptance. Agent selection filters
Soul and reflection records, while the shared User Model retains its recorded
scopes. Approval cards display the canonical Story retirement target and
revision, or the User Model kind, semantic key and current head replaced by
acceptance. Current heads must load before candidate approval is available.
Evidence is displayed as text, never executed as HTML.

My Agent shows the four Soul layers (Identity, Principles, Tone and Our story),
provenance and history. Restoring an older Soul revision appends a new revision
and includes the current revision for conflict detection. About me shows active
owner-authorized entries and the candidate review history; there is no User
Model rollback button. Effective Tone and per-key sources are read from the
gateway when available, without recalculating precedence in the browser. Older
gateways show configured and stored Tone separately. A Tone approval that would
lower `challenge`, or change a dial inside its 28-day cooldown, is refused by
the gateway and the card says why; the proposal stays pending for dismissal.
History shows proposal IDs and restored revision IDs when present, and
candidate state/action labels follow the UI locale.

The Tone card lists the owner's Tone exemplars and edits them (at most four,
with live UTF-8 byte counters per field; saving is disabled over a limit or when
a field has a line break). A save names the exemplars revision the editor started
from, so a change made elsewhere is a conflict and nothing is overwritten.
"Use as tone example" on an assistant reply in the chat opens this editor on My
Agent, prefilled with that reply and the owner's message before it. The draft
travels in router state only (not the URL or storage), line breaks stay visible
for the owner to remove, and nothing is stored until the owner saves.

These pages add no background notification channel or offline record cache.
Installability is covered by the separate phone checks above. Deploy the web
bundle alongside a gateway with the review APIs. Rolling back the web bundle
leaves canonical Soul and User Model records intact.

Run `npm run test:review`, the existing permission tests and `npm run build`
from `web/`. Validate the rendered owner entry, pending/empty/error states,
review actions and revision conflicts at 375px and desktop widths with
synthetic records before shipping. Desktop viewport tests do not prove a
physical phone or installed-service flow.

The browser regression fixture is `web/scripts/review-browser.test.cjs`. After
building, run it with an already-installed Playwright module selected by
`PLAYWRIGHT_MODULE` and optional Chrome executable selected by `REVIEW_CHROME`
(otherwise the installed Chrome channel is used). `REVIEW_SCREENSHOTS` chooses
the screenshot directory; it defaults to the system temporary directory. The
fixture launches an isolated context and synthetic localhost APIs, asserts
that pairing-disabled gateways never mint tokens, and tests stale proposals,
late history failures, rejected-candidate narrowing, focus and touch targets.
It installs no browser package and requires no production credentials.
