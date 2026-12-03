# Opt-in managed HTTPS reserve, Windows alpha

In Routes, select **Dev Connection** and load the signed HTTPS profile for
the current subscription. The native Windows client verifies the publisher,
primary origin, validity period and certificates before replacing its saved
profile. The device authenticates to the reserve with its existing DPAPI
installation identity. Signing out clears the approval. Both local proxy
and Wintun modes carry TCP through the reserve. The primary coordinator can
be offline while the reserve is in use.

## Legacy network slot

Use an existing signed and enabled network slot declaring an HTTPS connector
with the TLS layer. A separate client.connector-managed-https sidecar next to
client.installed-gpf is an object keyed by the exact configured HTTPS address.
The values contain only audience, ca_der and leaf_der. The two certificate
values are standard base64 of the DER trust anchor and exact server leaf.
Both the issuer POST and the CONNECT proxy are on that HTTPS address and
must negotiate HTTP/1.1 with the specified identity. Replace the public
metadata deliberately when the leaf rotates.

The core uses the existing paired Windows installation Ed25519 key, protected
by current-user DPAPI. It never creates another identity or moves key material
to the guest. The short-lived proxy grant is kept only in memory and never
placed into the manual credentials store or passed to WASM. One pinned proxy
407 response may refresh a grant and retry once; unavailable authorization
does not cause password fallback. An absent sidecar leaves manual connections
unchanged.

This shares the installed network-slot path. See the Windows desktop
opt-in below. Android also has an explicit signed approval importer.
Automatic signed metadata distribution is not implemented.

Expiry and server-side token rotation can close already established HTTPS
tunnels. Refresh here is on demand when opening a tunnel, not a promise
that an arbitrary long-running connection can migrate without interruption.

## Windows TrustTunnel desktop opt-in

The Alpha desktop and its localhost proxy can select a managed HTTPS slot
when the configured ordinary TrustTunnel transport is unreachable. A
reachable rejection of a certificate, device, or CONNECT destination
does not permit fallback. If startup used the first healthy ordinary
origin and later configured origins have not yet been tested, runtime
fallback stays disabled until restart; this change does not implement
runtime ordinary-origin election. A reserve-only start verifies active
device entitlement directly with the pinned issuer, not with a public
probe site, and reports `route: personal-https-reserve` on readiness.

For system VPN mode the reserve dials only addresses resolved before
capture, over the prepared Winsock physical interface. It adds no system
route exception for a reserve address. TLS continues to check both the
configured trust anchor/hostname and exact leaf. A removed or disabled slot
also terminates existing reserve connections. SOCKS5 UDP stays on ordinary
TrustTunnel and fails closed without it; SSH, manual peers, and Android
keep their prior behavior.

## Android installation signer boundary

The Android shell's `ui/android_identity.rs::reserve_signer` reuses the
existing pairing alias, label, and Ed25519 public identity. It does not
create a replacement if the pairing alias is absent. AndroidKeyStore
protects the existing HMAC key; signing uses the protocol's existing
transient derived Ed25519 key in app memory, not an exported private key
or a claim of hardware Ed25519. The JNI HMAC output array and the app's
temporary Rust buffer are wiped. The network core only consumes the
public key and signature from `AndroidReserveSigner`. The callback
cannot receive arbitrary bytes or choose a different protocol domain.
The pinned issuer is verified before the callback is invoked.

The Android service binds this capability only when a valid local signed
approval exists. No approval file ships by default, and the service
never treats a legacy Android network slot or unsigned data as approval.
The Android importer does not fetch or auto-approve a file; its signed
envelope is supplied by the distributor. No APK was produced by testing
this integration.

Fixture checks:
- `cargo test -p garlic-client --features alpha --lib --offline android_reserve_challenge_has_fixed_domain_and_bounds`
- `tests/link_lab/http_reserve_loopback.py` (from the server tree; pass
  the matching `garlic-client` test executable as the third argument).
  This exercises the actual callback boundary with a synthetic Ed25519
  identity against the pinned daemon. Running it just with the daemon
  does not exercise the app callback.
- The Android shell checks compile the real Java VM bindings in
  `android_identity.rs` via Rust/NDK; an on-device scratch package still
  must prove missing alias yields no signing, and existing pairing QR
  identity matches the signed reserve proof. Do not use an installed
  user's alias as a test fixture.

## Android explicit approved profile handoff

In Android use Settings -> HTTPS reserve -> Select signed file. The OS
document picker provides a bounded in-memory document; simply opening or
previewing it never writes anything. Review the signed primary, reserve,
and time remaining, and click Allow this reserve. The app revalidates the
same current primary and expiry, then atomically stores only the original
signed public envelope in its private
`getFilesDir()/android-https-reserve.approved.json`.
Choose Remove reserve approval to withdraw it. Removing or replacing
approval closes current reserve tunnels, and a replacement activates at
the next connection. The VPN loads only the private approved copy, not
raw external-storage data, Intent extras, arbitrary publisher keys,
bearer credentials, or plugin data. Only the distributor who controls
the existing build-pinned signing key can offer a real profile.

The envelope uses standard-base64 `payload` and `signature` as in release
metadata. Ed25519 signs
`b"Garlic Android HTTPS reserve profile v1\0" || payload_bytes` using the
build-pinned `GARLIC_RESERVE_PUBLISHER_KEY_B64` public key. Android prereleases
read the registry administrator's public key from `Garlic/registry-admin/publisher.pub`
under LocalAppData unless the build environment supplies this variable. The
reserve key authorizes only reserve profiles. Existing custom builds without
a separate reserve key use their `GARLIC_PUBLISHER_KEY_B64`. The UTF-8 payload
contains these exact fields:

- `version`: `1`
- `ordinary_origin`: exact canonical HTTPS origin selected inside the app
- `reserve_origin`: distinct canonical HTTPS origin
- `audience`: configured personal HTTPS grant ID
- `ca_der` and `leaf_der`: standard-base64 CA and leaf certificates
- `addresses`: one to four distinct signed IP strings for this reserve,
  no private, loopback or multicast addresses
- `expires_at`: Unix seconds, strictly future and no more than seven days
  in the future

The reserve opens sockets only to the signed IPs at the signed origin's
port, with no reserve DNS lookup. Each specific socket must pass the
active Android service's `VpnService.protect(fd)` before connecting.
There are no additions to Android VPN route exclusions. Even protected
connections still authenticate exact hostname, CA and leaf before asking
the app to sign an enrollment proof. It cannot replace an ordinary auth,
TLS or destination denial and does not carry UDP. Existing ordinary lease
monitoring behavior remains unchanged.

Linux synthetic tests cover signature/scope checks and exercising the
protected-socket callback on issuance and CONNECT, with no connect when
protection is refused. An Android scratch device/emulator is still needed
to test the platform's actual socket protection and AndroidKeyStore.


Importer fixture: compile only the local client test with
`GARLIC_PUBLISHER_KEY_B64=SAdaWX5yGhVuLgeZ3lzAxTJNxufq8c3UYlCGjsUyFd0=`
(fixed synthetic public key) and run the exact loopback fixture with
`GARLIC_TEST_ANDROID_IMPORT=1`. Never use this fixture key in a release.
It checks inert preview, an unchanged file after rejected approval, a
byte-exact atomic replacement and idempotent removal. The platform
document picker and confirmation flow still need a scratch-device test.
