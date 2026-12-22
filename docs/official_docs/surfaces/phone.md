# Agent Surfaces: Phone

The phone is the web home installed on a phone and woken by push (spec 3.3 §5.4). A wake-up
says only "A decision is waiting — Open the app to see it". **Decisions** carries the waiting
count on its heading, its tab and the app's icon; a decision answered here or elsewhere is one
line, "Send the October invoice · You said yes in Telegram at 07:31 · done once", which a tap
opens to show the exact command again and which answers nothing; a high-risk decision shows
the exact command and asks the person to confirm it is them before it is approved. The app
fills the screen and never scrolls as a page: each screen scrolls inside itself above the
tabs.

The `mobile` feature of `adk-surface` ships the phone's routes, Web Push from the person's own
kernel and "Confirm it's you". It implies `web`.

> **Note:** the phone is Beta. "Confirm it's you" checks passkeys with webauthn-rs, which links
> the system's OpenSSL: on Linux and macOS the system library (`libssl-dev`, Homebrew
> `openssl@3`), on Windows and in cross builds an OpenSSL the build can find
> (`OPENSSL_DIR`, or vcpkg on Windows). A build without `mobile` needs no OpenSSL.

```toml
[dependencies]
adk-surface = { version = "3.1.0", features = ["mobile"] }
```

## Serving the phone with `adk-rust up`

`adk-rust up --home-url` serves the phone beside the web home. The `mobile` feature of
`adk-cli` is opt-in, since it adds the OpenSSL dependency:

```sh
cargo install adk-cli --features mobile
```

The phone needs an https address the person's devices can reach. On a tailnet, Tailscale Serve
gives one, with a certificate, without opening a port to the internet:

```sh
export ADK_SERVE_TOKEN="$(openssl rand -hex 32)"
tailscale serve --bg 8080
adk-rust up --home-url https://kernel.tail1234.ts.net
```

| Flag | What it does |
|---|---|
| `--home-url <https URL>` | The address people open the home at. Pairing links open `<home>/ui/pair#code=…`, the WebAuthn relying party is its host, and the server answers its host and origin beside loopback. Telegram cards link to `<home>/ui/` |
| `--auth-token <token>` | Required with `--home-url` (or `ADK_SERVE_TOKEN`): behind a proxy every request comes from loopback, so the operator signs in to the home with the token and each phone with its device token |
| `--push-key <file>` | The VAPID key file replicas share; `<kernel home>/push.key` by default |

Quiet time comes from `[kernel] quiet_hours` in `harness.toml`. Without `--home-url` the
phone's routes answer `400 surface.phone.needs_home_url` ("start adk-rust up with --home-url").

## What the phone may do

A paired phone acts with its device token, scoped `read`, `decide` and `stop`, expiring and
revocable (spec 3.3 §10 K2, S-I7). It answers as the phone, by touch, never as the web home:

| On the phone | What happens |
|---|---|
| **Allow once**, **Always allow**, **Edit**, **Deny** on a low- or medium-risk call | Answered through `POST /api/surface/decisions/{id}/answer` at the version the card showed (S-I2); **Edit** sends the changed arguments as `editedArgs` |
| **Confirm it's you and approve** on a high-risk call or one that moves money | Face ID, Touch ID or the phone's screen lock, then the answer (§8.2). The plain answer route refuses it: `403 surface.confirm_presence`. A tool a mounted driver declares `publish_public` or `financial` is high risk whatever its request says, as on the kernel's own decide route and in chat (spec 3.2 K-I9), and `financial` moves money |
| **Deny** on a high-risk call | Answered at once: denying is always safe |
| **Take over**, then **Done**, on a call that asks for a secret | The secret goes to that one call through `POST /api/surface/decisions/{id}/take-over`, recorded as taken over on the phone. Only a phone takes over: a remote terminal's or a tray's token gets `403 surface.not_here` |
| **Stop all** | Every agent stops (`POST /api/surface/stop`, S-I10) |
| **Resume all**, send a message, change the mode, pair a device | Not on the phone: commands are closed to devices (`403 surface.not_here`) |

Every answer is recorded as `surface.decide` with `surface: "phone"`, `origin: {"kind":"touch"}`,
the device, and `presence: "confirmed"` when the person confirmed it is them.

A long command is cut short on its card. **Show the full command** draws it whole from its
arguments, and only then can it be approved (§7.1). The card also shows what the kernel says of
the decision beside its heading, such as a routine's schedule or what it may spend, and where
else it is shown.

A device's kind is set by whoever issued its pairing code. Only a device of kind `phone` reaches
the phone's routes; a remote terminal's token gets `403 surface.not_here` on them.

## Wake-ups

Each wake-up comes from the person's own kernel, encrypted for the phone (aes128gcm) and signed
with the kernel's VAPID key, with `Urgency: high` and a 12-hour TTL. Its body is
`{"v":1,"id":"…"}` and nothing else: no tool, argument, heading or agent (S-I5). The service
worker shows the fixed words, then reads the waiting count for the icon badge and acknowledges
the wake-up, which records its latency.

| When | What the phone gets |
|---|---|
| A decision starts waiting outside quiet time | One wake-up per paired phone of the person who may answer it |
| A decision starts waiting during quiet time | Nothing until quiet time ends; it is recorded as held |
| Quiet time ends, or the kernel starts | One wake-up per phone whose person has a waiting decision, whatever the number of decisions |
| The same moment on two replicas | One wake-up: each is claimed in the shared store before it is sent |
| The push service answers `404` or `410` | The subscription is removed; the phone subscribes again from **Memory** |
| The push service is busy (`429`, `5xx`) or out of reach on all three tries | Recorded as `dropped`, then sent again after a minute, the wait doubling up to an hour, while the decision waits outside quiet time; the end of quiet time or a restart sends what is left |

Quiet time is the kernel's (`[kernel] quiet_hours` in `harness.toml`, or a change made in the
home while the kernel runs). A wake-up follows the area of its run's process, and the default
area otherwise; the wake-up at the start and when quiet time ends follows the default area. A
wake-up held for quiet time follows a change made meanwhile: quiet time moved later holds it to
the new end. The wake-up at the end of quiet time covers every decision waiting for the
person, so a restart does not announce any of them again.

The claims that send each wake-up once are kept beside the device. Those of decisions that no
longer wait are removed when the kernel starts and every six hours; every attachment of a
device whose pairing ended goes then too.

A subscription must point at a browser's push service over https: Apple's
(`*.push.apple.com`), Google's (`fcm.googleapis.com`), Mozilla's (`*.push.services.mozilla.com`)
or Microsoft's (`*.notify.windows.com`). Anything else, an IP address or plain http is refused
with `400 surface.phone.push_endpoint`.

Every wake-up writes `surface.notify` with the device, the decisions it covers and its
outcome: `held`, `sent` or `dropped`. Subscribing and unsubscribing write `surface.phone.push`.

### The push key

The VAPID key is a P-256 key kept in the kernel home as `push.key`, readable by its owner only.
Every subscription remembers the id of the key it was made with, and a server sends only with
that key, so replicas share one key file. Deleting the file makes a new key; every phone then
allows notifications again: **Memory** shows **Allow notifications** for a phone subscribed
with the old key, and tapping it ends the old subscription and makes one with the new key.

## Confirm it's you

"Confirm it's you" uses a passkey: the phone's, set up within 10 minutes of pairing, or one on
the computer for the web home. A passkey is a platform credential with user verification,
attestation `none`, for the home's host as its relying party.

| Step | Route | Bound to |
|---|---|---|
| 1. Start | `POST /api/surface/decisions/{id}/confirm/options` `{version, answer, editedArgs?, expanded}` | The holder (this phone, or the person at the web home), the decision, its version, the answer and the edited arguments; single use, for two minutes |
| 2. The passkey | `navigator.credentials.get` on the device | The challenge of step 1, the home's origin and host |
| 3. Answer | `POST /api/surface/decisions/{id}/confirm` `{challengeId, credential}` | Checked against step 1, then the answer is decided with presence |

A confirmation started for one decision, answer or set of arguments is refused for any other,
used once, and refused once it is two minutes old. An assertion from another device's or
person's passkey, for another origin or host, without user verification, or with a signature
counter that went backwards is refused with `403 surface.phone.passkey_refused`. Presence never
comes from request metadata on these routes.

The two requests of one confirmation reach the same server: behind a load balancer, route them
with sticky sessions.

### Setting up a passkey

A passkey says the person is there from then on, so setting one up needs the person too. The
credential a browser or a client signs in to the home with is not enough:

| Where | What it needs | Without it |
|---|---|---|
| The web home, for this computer | A code from `adk-rust pair --kind computer`, run in a terminal on the kernel's own computer. It works once, for ten minutes, and pairs no device | `403 surface.phone.needs_code` or `403 surface.phone.code_refused` |
| A phone | A pairing code from `adk-rust pair --kind phone` in that terminal, or one the home issued and the person confirmed with their passkey on this computer | `403 surface.phone.not_confirmed`; the phone answers low- and medium-risk decisions |

| Case | What to do |
|---|---|
| The first passkey | Run `adk-rust pair --kind computer` and enter its code in the home |
| A second computer | The home offers the set-up while it lists no computer's passkey: remove the first, then set one up with a new code |
| A phone | **Add a phone or app** in the home on a computer with a passkey, or `adk-rust pair --kind phone` |
| Every passkey is lost | Remove them in the home, then set one up as the first. A terminal code is enough on its own, so a lost passkey locks nobody out |

Removing a passkey asks for no confirmation: it takes away a way to approve and adds none, and
with none left the next one needs a code as the first did. A removed passkey stays removed, and
confirms nothing. Setting one up writes `surface.phone.passkey` with `outcome: added`, the
credential's id and `presence`: `pairedLocal` for a terminal's code, with `codeOwner` naming who
ran the command, or `confirmed` for a phone the person confirmed in the home. Removing one
writes `outcome: removed`, and confirming a phone's code writes `surface.phone.pairing`. Each is
recorded first: a change that cannot be recorded is not made.

A phone paired before 3.1 keeps the passkey it has.

### In the web home

The person sets up a passkey on the computer with **Use your face or fingerprint on this
computer** in "Where you can say yes from": the home asks for the code that
`adk-rust pair --kind computer` shows in a terminal on the computer the agents run on
([above](#setting-up-a-passkey)). It is listed there as "Face or fingerprint on this computer" with **Remove**, and
recorded as `surface.phone.passkey`. Answering a high-risk call in the home then goes through
the same three steps: the commands route refuses the answer with `403
surface.confirm_presence`, and the home confirms with the computer's passkey. Without one, the
first step answers `403 surface.phone.no_passkey` and says where to set it up.

> **Important:** if a passkey cannot be used inside the installed app on a phone — it has none,
> or the check fails — the phone offers **Deny** only for high-risk calls, with "Approve it in
> the home on your computer". It never approves a high-risk call without presence.

## Installing and pairing

1. In the home on the computer, choose **Add a phone or app** in "Where you can say yes from".
   On a computer with a passkey the home first asks for your face or fingerprint, so the phone
   may set up its own. The home then shows a QR code, the link `https://<home>/ui/pair#code=…`
   and the code. Without that confirmation it says that the phone will answer everyday decisions
   only, and how to change that.
2. Open the link on the phone.
   - **iPhone:** Safari says "Add to Home Screen first" and shows the code. Add it, open the app
     from the Home Screen and type the code: a Home Screen app keeps its storage apart from
     Safari's.
   - **Android:** Chrome offers **Install the app**; the code is claimed in the app.
3. Tap **Pair this phone**, then **Allow notifications**, then **Use your face or fingerprint**.
   Notifications that cannot be turned on do not stop pairing: the phone says why — the
   browser or the phone's settings block them — and **Memory** offers them again. A phone whose
   code did not show the person was there is not asked for a face or fingerprint; it says to
   approve high-risk decisions in the home.

From a terminal on the kernel's own computer, `adk-rust pair --kind phone` issues a phone's code
with its link, and the phone may set up its passkey. Over `--server`, the phone it pairs answers
everyday decisions only. A code
issued without `--kind phone` pairs a remote terminal and carries no link. A pairing link
opened on a phone that still holds an older token claims the new code.

The home lists the phone as "Your phone · asks for your face or fingerprint" once its passkey
is set up.

The device token is kept in the app's IndexedDB, so it survives a relaunch; a script running in
the page can read it, as it can the operator's token in the web home. **Sign out** in **Memory**
ends the phone's wake-ups and forgets the token; **Remove** in the home revokes it, ends its open
feeds and removes its push subscription and passkey. If the system clears the app's storage, the
phone pairs again. When a read fails, the phone says so rather than that nothing waits; once its
pairing has ended or it was removed, it offers **Pair this phone again**.

The phone's shell opens for a pairing link, for a browser holding a device token, and for the
app installed on a device whose main pointer is touch. The home installed on a computer opens
the home.

## Mounting the phone

```rust
use std::sync::Arc;

use adk_core::{InMemoryApprovalStore, StoreApprovalService};
use adk_kernel::pairing::{InMemoryDeviceStore, Pairing};
use adk_session::InMemorySessionService;
use adk_surface::mobile::{Phone, PushDoorbell, PushKey};
use adk_surface::{LocalSource, SurfaceEngine};

fn phone_routes(home: &std::path::Path) -> Result<axum::Router, Box<dyn std::error::Error>> {
    // The doorbell hears about every decision; add it to the approval service first.
    let doorbell = Arc::new(PushDoorbell::new());
    let approvals = Arc::new(
        StoreApprovalService::new(Arc::new(InMemoryApprovalStore::new()))
            .with_notifier(doorbell.clone()),
    );
    let source = LocalSource::builder("adk-rust")
        .sessions(Arc::new(InMemorySessionService::new()))
        .approvals(approvals.clone())
        .build()?;
    let engine = SurfaceEngine::builder(Arc::new(source)).stops_need("operator").build();
    let pairing = Pairing::new(Arc::new(InMemoryDeviceStore::new()));
    let phone = Phone::builder(engine.clone(), pairing)
        .home_url("https://home.example.ts.net")
        .push_key(PushKey::load_or_create(&home.join(PushKey::FILE))?)
        .doorbell(doorbell)
        .approvals(approvals)
        .build()?;
    // Wake-ups start once a Tokio runtime runs.
    let _push = phone.start_push()?;
    Ok(adk_surface::web::router(engine.clone())
        .merge(adk_surface::web::devices_router(engine))
        .merge(adk_surface::mobile::router(phone)))
}
```

Mount the merged router with `ServerBuilder::add_api_routes` and the page with
`ServerBuilder::add_root_routes(adk_surface::web::home())`. For devices to reach these routes
with their tokens, the pairing opens them with
`Pairing::with_device_routes(Arc::new(adk_surface::web::device_scope_for))`, the server's
extractor is a `DeviceTokenExtractor`, the engine's routes come from
`adk_surface::web::router_with_devices`, and `adk_kernel::control::guard_devices` wraps the
built app. The `scripted_phone` example of `adk-surface` is a complete server: a scripted kernel
whose held calls are all high risk, which the phone's end-to-end test pairs, confirms on and
approves from:

```sh
cargo run -p adk-surface --features mobile --example scripted_phone -- 8799 /tmp/phone-workspace
```

The example prints the code that sets up a passkey in the home.

Open `http://localhost:8799/ui/`, not `127.0.0.1`: a passkey's relying party is a domain. The page serves the service worker
(`/ui/sw.js`), the manifest (`/ui/manifest.webmanifest`) and the icons with `Cache-Control:
no-cache`.

Without a home URL, the phone's routes answer `400 surface.phone.needs_home_url`. The home URL
must be https, or `http://localhost` for tests: WebAuthn needs a secure context and refuses IP
addresses.

## Routes

`adk_surface::mobile::router` serves these under `/api`, beside the engine's routes. Their
wire types are in `adk_surface::web`.

| Route | Who | Answer |
|---|---|---|
| `GET /surface/phone` | A phone, the web home | `PhoneInfo`: `pushKey`, `rpId`, `passkey`, `push`, `canAddPasskey` |
| `PUT /surface/phone/push` `{endpoint, keys: {p256dh, auth}}` | A phone | Subscribes it to wake-ups |
| `DELETE /surface/phone/push` | A phone | Ends its wake-ups |
| `POST /surface/phone/push/received` `{id}` | A phone | Acknowledges a wake-up; `204` |
| `GET /surface/phone/push/deliveries` | The operator | `DeliveriesResponse`: the latest acknowledged wake-ups |
| `POST /surface/phone/passkey/options` `{code}`, then `POST /surface/phone/passkey` | The web home with a terminal's code; a phone within 10 minutes of pairing, with no body | Sets up a passkey ([above](#setting-up-a-passkey)) |
| `POST /surface/phone/pairing/confirm/options` `{code}`, then `POST /surface/phone/pairing/confirm` | The operator | Confirms a phone's pairing code with the operator's own passkey; `204` |
| `DELETE /surface/phone/passkey/{id}` | The web home | Removes a computer passkey of the caller |
| `POST /surface/decisions/{id}/confirm/options`, then `POST /surface/decisions/{id}/confirm` | A phone, the web home | "Confirm it's you" for one answer ([above](#confirm-its-you)) |
| `POST /surface/agents/confirm/options`, then `POST /surface/agents/confirm` | The web home | "Confirm it's you" for a change that adds an agent or lets one do more at high risk ([Your Agents](agents.md)); a phone never makes one |
| `POST /surface/phone/qr` `{url}` | The operator | The pairing link as a QR code, `image/svg+xml`; the link must start with the home's URL |
| `GET /surface/phone/devices` | The operator | `PhoneDevicesResponse`: each paired phone's passkey and push, and the computer passkeys |

The operator is a person in the `operator` group (`PhoneBuilder::operator_group` names
another), never a device; a person outside the group gets `403 surface.operator_only`. A paired
device gets `403 kernel.unauthorized` on the routes no device scope covers: the operator's,
`DELETE /surface/phone/passkey/{id}`, the pairing confirmation and both agent confirmations. A paired device whose kind is
not `phone` gets `403 surface.not_here` on the others, and the person at the web home gets it on
the push routes. Without a home URL, `GET /surface/phone`,
`PUT /surface/phone/push`, the passkey set-up, the confirmations and the QR code answer `400
surface.phone.needs_home_url`.

## When a native app follows

A native wrapper (Capacitor, or Tauri once it has first-party remote push) follows only when one
of these triggers fires (spec 3.3 §5.4):

- iOS web push misses decisions in dogfooding;
- voice must keep working with the screen off;
- or the project funds a push relay and app-store accounts.

A fourth is recorded for this package: passkeys do not work inside an installed iOS Home Screen
app.

## Tested devices

| Device | System | Browser | Push | Passkey in the installed app |
|---|---|---|---|---|
| — | — | — | Not yet run | Not yet run |

## Push delivery

| Period | Wake-ups | Median latency | Missed |
|---|---|---|---|
| — | — | — | — |

## Related

- [The Engine](index.md) — feed, projection, commands and what each surface may decide
- [The Web Home](web-home.md) — the page the phone installs
- [Pairing](../kernel/pairing.md) — device codes, tokens and scopes
