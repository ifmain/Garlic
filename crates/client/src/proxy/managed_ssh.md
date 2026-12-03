# Managed SSH reserve (alpha, provisioned test installations)

This is opt-in. The installed signed network slot must already allow the
ssh scheme and the SSH wire layer. An operator-provisioned slot may add a
client.connector-managed-ssh sidecar next to client.installed-gpf. It is
a JSON object keyed by the exact installed ssh address. Each value has only
user, host_fingerprint and identity_fingerprint. The fingerprints must use
the OpenSSH SHA256 format: host_fingerprint pins the remote server, and
identity_fingerprint identifies one locally held Ed25519 public key.

The private key must remain with the current user's local OpenSSH agent.
On Windows the connector uses the OpenSSH agent named pipe; on supported
Unix desktops it uses SSH_AUTH_SOCK. The connector does not start an agent,
load private keys, enable agent forwarding, send a password, or fall back to
password if the configured key is absent or rejected. If this sidecar is
absent the existing manual SSH configuration is unchanged. Android
provisioning is not implemented by this mode.

Garlic has no automatic managed SSH provisioning or managed HTTP proxy
issuer in this slice. An approved registry operator may issue and redeem a
device-signed, one-time SSH enrollment. Removing its grant affects new
SSH authentication once the server reads the current authorized-key source;
it does not itself terminate established connections. Do not copy private
keys directly into a profile or publish their material.
