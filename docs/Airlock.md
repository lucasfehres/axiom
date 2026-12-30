# Airlock

Design for putting authentication and HTTPS in front of plain-HTTP workloads, without changing them. Status: **phases 1 and 2 are built**: YubiKey certificates, with a test app behind them, and passkeys, with DavMail's web desktop, Prometheus, Alertmanager, Thanos, Loki, Ceph's dashboard, vrh and a test app behind them. Apps outside the cluster can [dial in](#serve-an-app-from-outside-the-cluster). Everything from phase 3 on is a design. Items marked _unproven_ still have to be tested.

## Summary

- Each protected Pod gets an Envoy sidecar that terminates TLS with a real Let's Encrypt certificate. The gateway only passes the encrypted stream through, based on SNI.
- For the strongest level, Envoy requires a client certificate whose key was generated on a YubiKey. Without one the TLS handshake fails, and **no connection to the app is ever opened**.
- A single static Cilium policy blocks every other way into the Pod. If sidecar injection breaks, the app is unreachable, not exposed.
- Machines use the same mechanism on a second port. Their identity is their ServiceAccount, as a short-lived certificate.
- Who gets in is set with annotations on the Pod plus `AccessGroup` / `ClusterAccessGroup` resources.
- Services on VMs have no Pod to put a sidecar in. They run the same Envoy config as a NixOS module.

## Using phase 1

| Where | What |
| --- | --- |
| `flux/infrastructure/airlock/` | The passthrough gateway (`10.67.3.8`) and the network lock |
| `flux/components/airlock/` | Kustomize component that adds the sidecar, plus the CA and the list of people |
| `flux/apps/utilities/airlock-whoami/` | Test app, and the example to copy for the next app |
| `flux/apps/authentication/rauthy/`, `rauthy-postgres/` | The login site for passkeys, `auth.lucasfehres.nl`, and its database |
| `flux/components/airlock-passkey/` | The sidecar for apps that people open with a passkey |
| `flux/apps/utilities/airlock-whoami-passkey/` | Test app with a passkey, and the example to copy for such apps |
| `flux/apps/utilities/airlock-tunnels/` | Where apps outside the cluster dial in |
| `airlock/` | Rust CLI that enrols YubiKeys and provisions tunnels, with the client library in `tunnel/` and the relay in `relay/` |
| `ci/chainsaw/airlock/`, `airlock-passkey/`, `airlock-tunnels/` | Integration tests, with software keys, up to the login page, and with a stand-in for the login site |

### Enrol a YubiKey

You need two: one that becomes the CA and then stays offline, and one per person to use every day. The commands use empty slots (9c on the CA, 9a on the other), and only overwrite a key with `--replace-key`. Change the default PIN and management key first with `ykman piv access`.

```sh
nix-shell airlock/shell.nix
ykman list --serials
cargo run --manifest-path airlock/Cargo.toml -- ca-init --ca-device <CA serial>
cargo run --manifest-path airlock/Cargo.toml -- enroll <username> --device <serial> --ca-device <CA serial>
```

With only one YubiKey, use its serial for both, and add `--ca-slot 82` to both commands to put the CA in a slot that nothing else uses. This is weaker: whoever has that YubiKey and its PIN can also sign certificates for other keys. Those keys still don't get in without a pin in Git. Once there is a second YubiKey, move the CA to it.

If slot 9a is in use, `--replace-key` destroys the key in it and creates a new one. That can't be undone, so first check what uses the old key, such as macOS login (`sc_auth identities`) and SSH.

Then add the printed line to `flux/components/airlock/people.yaml`, and commit it with `people-hardware.pem` and the public key that `enroll` wrote to `people-keys/`. CI refuses a pin without its public key, because it couldn't tell which cryptography that person uses. To remove someone, delete both. Certificates last a year. To renew one, run `enroll` again with `--existing-key`, which keeps the same pin.

`airlock verify --device <serial>` checks a key that is already on a YubiKey without changing anything. `--existing-key` can also enrol such a key, if it was generated on the device and needs a PIN and a touch. It replaces the certificate in slot 9a, so anything that uses the old one stops working.

### Move the CA

The CA key can't leave its YubiKey, so moving means creating a new CA and signing everyone's certificate again. Their keys and pins stay the same. The same goes for a lost CA: nobody is locked out until their certificate expires, but nobody can be enrolled either.

1. Run `ca-init` for the new YubiKey with `--ca new-ca.pem`. Append that file to `flux/components/airlock/people-hardware.pem`, and merge. Airlock now accepts both CAs.
2. Run `enroll` with `--existing-key --ca new-ca.pem` for every YubiKey.
3. Remove the old certificate from `people-hardware.pem`, and merge.

### Protect another app

1. Copy `envoy.yaml`, `tls.yaml`, `certificate.yaml`, `tlsroute.yaml` and `service.yaml` from the test app, and change the hostname and port.
2. Label the workload `airlock.axiom.lucasfehres.nl/inject: "true"`, and add the component to its `kustomization.yaml`.
3. Add the hostname to the DNS annotation in `flux/infrastructure/airlock/gateway.yaml`, and remove the app's old `HTTPRoute`.
4. Allow any other port that has to stay reachable, such as metrics, with an extra network policy.

All apps currently share one list of people. Groups and levels come with the controller.

### Usernames

Everyone has one username, such as `lucasf`, which apps get as `X-Airlock-User` at every access level. It has 2 to 62 lowercase letters, digits and dashes, and starts with a letter.

- **At the login site**, people pick it on their account page, or you fill it in for them in Rauthy's admin pages. It is unique, and only an admin can change it once it is set. Someone without one can log in but gets a 403 from every app.
- **In a certificate**, it is the name that you give to `enroll`. Nothing checks that it matches the login site, so give the same person the same name.

To change someone's name, change it in Rauthy, and run `enroll <new name>` with `--existing-key`, which keeps their key and pin. Apps see a changed name as a new person. Never give a name that someone used before to someone else.

### Log in with a passkey

People and their passkeys live in Rauthy, not in Git. The first account has the e-mail address and password from the Secret `rauthy-secrets` (see [Kubernetes.md](Kubernetes.md)).

1. Log in at `https://auth.lucasfehres.nl/auth/v1/account`, choose a username, and register a passkey under **MFA**. Register a second one on another device: there is no e-mail reset.
2. Convert the account to passkey only in the same place. After that the password no longer works.

Someone else needs an account from you, a username, and the group `admin`, which is the only group that Airlock lets in for now. That group doesn't make them an administrator of Rauthy; the role `rauthy_admin` does.

To protect an app with a passkey, follow the steps above with these differences:

1. Copy from `airlock-whoami-passkey`, and use the component `airlock-passkey`.
2. Add a client for the app to `flux/apps/authentication/rauthy/bootstrap/clients.json`. Rauthy restarts and applies it. A client that you remove from the file has to be deleted in Rauthy as well.

Apps that an operator or a Helm chart runs can't easily get a sidecar. Prometheus, Alertmanager, Thanos, Loki, Ceph's dashboard and vrh have one Airlock Pod in front of them instead, in `flux/infrastructure/observability/airlock`. The last hop, from that Pod to the app, is plain HTTP. Network policies let only that Pod and the workloads that need their data reach Prometheus, Alertmanager, Thanos and Loki, so **something new that queries those has to be added there**.

Three ways around that Pod remain:

- `loki-write` has no login, as machines send their logs to it.
- Ceph's dashboard can be reached from inside the cluster, where only its own password protects it. A mistake in a policy on Ceph's manager could disturb the storage.
- vrh runs on the home network, where anyone can open its port directly.

Don't put qBittorrent behind a passkey: a phone app uses its API.

To lock someone out, disable their account in Rauthy. Logging out at the login site ends the sessions of all apps too. Apps notice when their token is renewed, which is at most an hour later. Restarting an app's Pod ends all its sessions at once.

### Serve an app from outside the cluster

A Rust app can appear at `https://<name>.apps.internal.axiom.lucasfehres.nl` without listening on a port. It connects out to Airlock with a certificate, and that certificate decides its hostname and who may open it. Nothing has to change in Git or in Rauthy per app.

Make the certificate, from the root of this repository:

```sh
nix-shell airlock/shell.nix
cargo run --manifest-path airlock/Cargo.toml -- provision <name> --ca-device <CA serial>
```

Add `--ca-slot 82` if the CA is in that slot. The YubiKey asks for its PIN and a touch. This writes `<name>.tunnel.pem`, with the certificate and its private key. Copy that to the app and keep it secret: whoever has it can serve that hostname.

| Option | Who gets in |
| --- | --- |
| (none) | The group `admin` |
| `--group <group>` | A group in Rauthy. Can be repeated. |
| `--user <username>` | One person. Can be repeated. |

Matching any of them is enough. Everyone has to log in with a passkey first, and there is no option for a public app. `--days` sets how long the certificate is valid (365 by default, 825 at most). To change who gets in, or to renew, provision again with another `--out`, and restart the app with the new file.

In the app:

```toml
[dependencies]
airlock-tunnel = { git = "https://github.com/lucasfehres/Axiom" }
```

```rust
let app = axum::Router::new().route("/", axum::routing::get(|| async { "Hello" }));
let identity = airlock_tunnel::Identity::from_pem_file("hello.tunnel.pem")?;
airlock_tunnel::serve(identity, app).await?;
```

`serve` takes an Axum `Router` or any other Tower service. It reconnects by itself, and only returns when that is no use, such as when the certificate has expired. WebSockets work. `X-Airlock-User` has the username. Several copies of an app can use the same certificate, and share the requests.

- **Reaching Airlock.** The app needs to reach `tunnel.internal.axiom.lucasfehres.nl:443`, which has a private address. So it has to be on the VPN, the home network, or another network that routes to it.
- **Revoking.** Add the pin that `provision` printed to `flux/apps/utilities/airlock-tunnels/revoked.txt`. An app that is connected can stay for up to an hour, unless you restart the Pod.
- **One login for all of them.** Rauthy only accepts callback addresses that it knows, so the login goes through `login.apps.internal.axiom.lucasfehres.nl` and its cookies cover every app under `apps.internal`. They are removed before a request goes to an app, and an app can't set them in a response. Its JavaScript could still set such a cookie, which at worst logs a visitor in as someone else. So only provision apps that you trust.
- **Restarts.** When the relay's Pod restarts, everyone logs in again, and apps are back within seconds.

#### How it works

```mermaid
flowchart LR
    U[Browser] -- TLS --> G[Airlock gateway<br/>SNI passthrough]
    A[App, anywhere] -- mTLS, outgoing --> G
    subgraph Pod
        E[Envoy<br/>:8443 people, :9443 apps] <-- loopback --> R[Relay]
    end
    G --> E
```

1. The app opens a TLS 1.3 connection with its certificate. Envoy only accepts one from the CA with an identity under `spiffe://tunnels.axiom.lucasfehres.nl/`.
2. The app asks to upgrade the connection to `airlock-tunnel`. Envoy adds the certificate, and the relay reads the hostname and rules from it. It refuses a revoked certificate, and anything in it that it doesn't know.
3. From then on the roles are reversed: the app is an HTTP/2 server on the connection that it opened, and the relay is its client.
4. People log in at Envoy like for any app with a passkey. The relay finds the tunnel for the hostname, checks the group or username, and passes the request on.
5. After 45 minutes the app opens a new tunnel and lets the old one finish, as Envoy ends every connection after an hour.

The CA is the one that signs people's certificates. That is safe in both directions: people need a pin in Git, and a tunnel needs an identity that `enroll` never gives.

Envoy has reverse tunnels of its own. They aren't used here because, in 1.40, they continue without TLS after the handshake, and Envoy calls them experimental.

## What the cluster dictates

| Fact | Consequence |
| --- | --- |
| Gateways terminate TLS and forward plain HTTP. | A gateway check doesn't protect the Pod from other Pods. TLS has to end in the Pod. |
| `secure-gateway/gateway.yaml` waits for traefik/traefik#11975. It is now closed (milestone 3.8; the cluster runs 3.6.7). | Traefik can soon do mTLS itself, but per Gateway or port, not per host, and only up to the gateway. See [Alternatives](#alternatives). |
| Authentik was removed (`7aa7bdf`), so there was no identity provider. | Certificate levels work without one. Passkeys got a small new one, Rauthy. |
| Plane, GitLab, Forgejo, Harbor, attic, qBittorrent and vrh are `Endpoints` pointing outside the cluster. | A Pod sidecar can't cover them. |
| Kubernetes is 1.34. Pod Certificates went GA in 1.37. | Use cert-manager's `csi-driver-spiffe` for machine identity now and replace it later. |
| The API server has `anonymous-auth=false`. | Envoy can't fetch the ServiceAccount signing keys (JWKS). The controller has to copy them into its config. |
| Cilium's `mesh-auth-enabled` is false, and there is no default-deny policy. | Any Pod can currently reach any other Pod's HTTP port. |

## How a connection works

```mermaid
flowchart LR
    U[Browser + YubiKey] -- TLS --> G[Airlock gateway<br/>SNI passthrough]
    G -- same TLS stream --> E
    M[Client Pod<br/>ServiceAccount certificate] -- mTLS :9443 --> E
    subgraph Pod
        E[Envoy sidecar<br/>:8443 people, :9443 machines] -- HTTP on loopback --> A[App :8080]
    end
    X[Any other Pod or network] -. dropped by Cilium .-> A
```

With `hardware-certificate`, in order:

1. The gateway reads the SNI and forwards the stream. It has no key and sees no HTTP.
2. Envoy asks for a client certificate and names only the acceptable CA, so browsers offer only the right one.
3. The YubiKey signs the handshake, after PIN and touch.
4. Envoy checks the chain against the hardware CA **and** the public key against the pins of the allowed people. On failure the connection ends here.
5. Only after a valid HTTP request arrives does Envoy connect to the app.

The gateway and Envoy do accept TCP before authentication, so Envoy's TLS stack is the attack surface. The app is not.

For `passkey`, Envoy has to serve a login redirect, so HTTP reaches **Envoy** first. It still never reaches the app before login.

## Access levels

| Level | Proof | Before HTTP? | Needs IdP |
| --- | --- | --- | --- |
| `password` | `amr` has `pwd` | No | Yes |
| `totp` | `pwd` and `otp` | No | Yes |
| `passkey` | `mfa`, which Rauthy only gives after a passkey | No | Yes |
| `hardware-key` | A passkey that attests it is on a hardware key. Rauthy can only require that for everyone at once, not per app | No | Yes |
| `certificate` | Certificate from the software or hardware people CA | Yes | No |
| `hardware-certificate` | Certificate from the hardware people CA only | Yes | No |

Only `passkey` and `hardware-certificate` are built. Rauthy has no TOTP, and turning on its e-mail codes or `optional_select_mfa` would make `mfa` mean less than a passkey.

Levels are `ClusterAccessLevel` resources with a numeric `strength`, so new combinations (such as `hardware-certificate` plus `totp`) need no code. Only cluster scope can define them.

A client certificate belongs to a connection, not a path. "Certificate only for `/admin`" therefore needs its own hostname.

### Proving that a key is on a YubiKey

A normal certificate can't show where its key lives, so this is checked once, at enrolment:

1. Generate the key **on** the YubiKey in PIV slot 9a, with PIN policy `once` and touch policy `cached`. (`always` asks for a touch on every connection, and browsers open several.)
2. Get the attestation certificate and verify it against Yubico's root. It exists only for keys generated on the device, and states the PIN and touch policy. Firmware 5.7.4 and later chains to a different root than older firmware, so ship both.
3. Sign the certificate with the **hardware people CA**. This CA's key lives on a second, offline YubiKey. The cluster holds only its public certificate, so even a cluster-admin compromise can't create a certificate for a person.
4. Put the public key's SHA-256 in Git as a `ClusterIdentity`.

The Rust CLI in `airlock/` does this, see [Enrol a YubiKey](#enrol-a-yubikey). Enrol two YubiKeys per person, so that losing one is not a lockout.

**Revocation** is removing the pin in Git. Envoy picks up the changed file without a restart and refuses new connections with the old key. Connections that are already open need two limits, both set to one hour:

- `max_connection_duration` ends ordinary connections. It does **not** end a request that is still running.
- `max_stream_duration` ends running requests and WebSockets. Without it, a revoked user keeps an open DavMail desktop for as long as they like. The price is that such sessions have to reconnect every hour.

Worst case is the time until Flux and the Pod's ConfigMap have updated, plus that hour. Restarting the Pod is immediate. TLS session resumption is disabled as well, as a precaution: in the test, changing the pins already invalidated old sessions.

## Configuration

People and their keys are cluster scoped, so a namespace can't invent an identity:

```yaml
apiVersion: airlock.axiom.lucasfehres.nl/v1alpha1
kind: ClusterIdentity
metadata:
    name: lucas
spec:
    certificates:
        - name: yubikey-daily
          spkiSha256: <base64>
        - name: yubikey-backup
          spkiSha256: <base64>
    # used by the IdP levels
    oidcSubject: <sub>
---
apiVersion: airlock.axiom.lucasfehres.nl/v1alpha1
kind: ClusterAccessGroup
metadata:
    name: owners
spec:
    identities: [lucas]
---
# usable only by Pods in the same namespace
apiVersion: airlock.axiom.lucasfehres.nl/v1alpha1
kind: AccessGroup
metadata:
    name: metrics-readers
    namespace: davmail
spec:
    serviceAccounts:
        - namespace: observability
          name: prometheus-kube-prometheus-prometheus
```

The workload asks for what it needs in its Pod template:

```yaml
metadata:
    labels:
        airlock.axiom.lucasfehres.nl/inject: "true"
    annotations:
        airlock.axiom.lucasfehres.nl/host: davmail.internal.axiom.lucasfehres.nl
        airlock.axiom.lucasfehres.nl/app-port: "14500"
        # people: every rule is <group>=<level>; any matching rule is enough
        airlock.axiom.lucasfehres.nl/people: cluster/owners=hardware-certificate
        # machines, on :9443
        airlock.axiom.lucasfehres.nl/machines: metrics-readers
```

- **Labels and annotations rather than env vars.** Policies can select on labels, and most Helm charts expose both. Env vars can do neither, and they'd mix app settings with security settings.
- **No default access.** A missing or unknown group, level or host gives a config that rejects everyone.
- **Floor per namespace.** `airlock.axiom.lucasfehres.nl/min-level` on a Namespace sets the weakest level allowed there. A `ValidatingAdmissionPolicy` rejects anything lower.
- **Identity for the app.** Envoy removes any incoming `X-Airlock-*` headers and sets `X-Airlock-User` to the [username](#usernames) itself. Apps such as Grafana can use it for single sign-on.

## Components

| Component | Choice | Why |
| --- | --- | --- |
| Data plane | Envoy as a native sidecar (init container with `restartPolicy: Always`) | Starts before the app and stops after it. No home-made TLS code. |
| Injection | Kustomize component first, then a Kyverno mutate policy | Kyverno is already here. It must be `failurePolicy: Fail`, limited to labelled Pods, unlike the fail-open OSD policy. |
| Control plane | A small controller in Rust (`kube-rs`) | The CRDs are generated from Rust types. It turns CRDs and workload annotations into one ConfigMap per workload. Envoy watches the files, so running Pods survive a controller outage. |
| Server certificates | cert-manager with the existing `letsencrypt` issuer, one per host | See the coalescing trap below. A shared wildcard would also put one private key in every namespace. |
| Entry | A separate passthrough Gateway on its own IP | See the coalescing trap below. |

The controller reads annotations from the **Deployment, StatefulSet or DaemonSet**, not the live Pod, so a compromised Pod can't weaken itself by patching its own annotations.

### Login pages

- **Certificate levels have no page.** The browser shows its own certificate picker and the OS asks for the PIN. A refused handshake gives a browser error page, which can't be styled, because it happens before HTTP.
- **Passkeys** use one shared login site, `auth.lucasfehres.nl`, served by Rauthy. Envoy redirects there and back with OIDC. Sidecars never see a password and serve no login pages of their own.
- **Logged in, but not allowed** (wrong group or too weak a level) gets a plain 403 from Envoy.

### How the passkey level works

1. Envoy's OAuth2 filter sends the browser to Rauthy, and exchanges the code it comes back with for a token. Each app is a public client with PKCE, so there are no client secrets.
2. Envoy keeps the token in an encrypted cookie. The key is made when the Pod starts and stays in its memory.
3. A separate filter checks the token's signature, issuer and audience on every request. Another checks for `mfa` and the group. A mistake in the OAuth2 filter alone therefore doesn't let anyone in.
4. The login cookies are removed before the request goes to the app. Envoy would otherwise hand it the decrypted token.

- **Other sites.** Browsers treat all of `*.lucasfehres.nl` as one site, so another app there could send requests with your cookie. Envoy refuses any `Origin` but the app's own, which also covers WebSockets.
- **What `mfa` proves.** Rauthy derives it from having a passkey, not from having just used one. `session_renew_mfa` closes that gap by asking for the passkey at every login.
- **One IP address.** The gateway passes TLS through, so Rauthy sees every visitor as the gateway. Its IP blocking is off, as it would lock out everyone.
- **Passkeys are tied to `auth.lucasfehres.nl`.** Moving the login site to another name means that everyone has to register again. The name is public, but it points to a private address, so the site is only reachable from your own networks.
- **Passwords** are stored as Argon2id hashes, and of passkeys Rauthy only has the public key. Both are in Postgres (`flux/apps/authentication/rauthy-postgres`). Rauthy's own volume only holds a cache.
- **Backups** go to S3 like those of the other databases: every night, plus the changes in between every 15 minutes, kept for 7 days. Restoring one also needs `ENC_KEYS` from the Secret `rauthy-secrets`, which isn't in it.
- **Sessions** renew every hour, and end after 12 hours without use.

The login site itself can't sit behind an IdP level, or nobody could log in.

### Gateway

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata:
    name: airlock-gateway
    namespace: kube-system
spec:
    gatewayClassName: cilium
    infrastructure:
        annotations:
            lbipam.cilium.io/ips: "10.67.3.8"
            # like internal-gateway: list each protected host. These beat the *.internal wildcard.
            external-dns.alpha.kubernetes.io/hostname: davmail.internal.axiom.lucasfehres.nl
    listeners:
        - name: passthrough
          protocol: TLS
          port: 443
          hostname: "*.internal.axiom.lucasfehres.nl"
          tls:
              mode: Passthrough
          allowedRoutes:
              namespaces:
                  from: All
---
apiVersion: gateway.networking.k8s.io/v1
kind: TLSRoute
metadata:
    name: davmail-airlock
    namespace: davmail
spec:
    parentRefs:
        - name: airlock-gateway
          namespace: kube-system
    hostnames:
        - davmail.internal.axiom.lucasfehres.nl
    rules:
        - backendRefs:
              - name: corporate-davmail-airlock
                port: 8443
```

It holds no certificates, so it doesn't need `just sync-gateway-certs`.

**The coalescing trap.** Browsers reuse an HTTP/2 connection for another host when the certificate covers it and the IP is the same. With the existing `*.internal` wildcard on the same IP, a browser that has Prometheus open could send DavMail requests down that connection, to the wrong gateway. The separate IP and per-host certificates prevent it. Envoy also answers `421` to any unexpected `Host`, which tells the browser to open a new connection.

Public services go through Traefik on the shared node IP, so a separate IP is not available there. They'd need names that the `*.axiom` certificate doesn't cover, such as `<app>.airlock.axiom.lucasfehres.nl`.

### Network lock

Phase 1 has only the first rule. The Traefik and machine rules follow when something uses them.

```yaml
apiVersion: cilium.io/v2
kind: CiliumClusterwideNetworkPolicy
metadata:
    name: airlock
spec:
    endpointSelector:
        matchLabels:
            airlock.axiom.lucasfehres.nl/inject: "true"
    ingress:
        # people, through Cilium's gateway or Traefik
        - fromEntities:
              - ingress
          toPorts:
              - ports:
                    - port: "8443"
                      protocol: TCP
        - fromEndpoints:
              - matchLabels:
                    k8s:io.kubernetes.pod.namespace: kube-system
                    app.kubernetes.io/name: traefik
          toPorts:
              - ports:
                    - port: "8443"
                      protocol: TCP
        # machines
        - fromEntities:
              - cluster
          toPorts:
              - ports:
                    - port: "9443"
                      protocol: TCP
```

This is what makes "no other way in" true. It needs no controller and no webhook. Its limits:

- **Policies add up.** Another policy selecting the same Pod can reopen the app port, and Helm charts often ship some that let everyone in. Thanos' are turned off for that reason. `ci-lint` must reject a policy that opens an `app-port`.
- **Traffic from the Pod's own node is allowed**, as Cilium does by default for kubelet probes. `hostNetwork` Pods and root on that node can therefore reach the app port.
- **Removing the label removes the lock.** Give namespaces that hold only protected workloads a namespace-wide default-deny as well.
- `kubectl port-forward` still works for cluster admins. That is the break-glass route.
- Prometheus loses direct access to metrics ports. Scrape through `:9443`, or allow that one port.

### Envoy, the essential part

```yaml
# people, :8443, hardware-certificate
require_client_certificate: true
common_tls_context:
    alpn_protocols: [h2, http/1.1]
    validation_context:
        trusted_ca: { filename: /airlock/ca/people-hardware.pem }
        verify_certificate_spki: [<pins of everyone in the allowed groups>]
disable_stateless_session_resumption: true
disable_stateful_session_resumption: true

# in the HTTP connection manager
common_http_protocol_options:
    max_connection_duration: 3600s
    max_stream_duration: 3600s
    headers_with_underscores_action: REJECT_REQUEST
```

- The pins are loaded from a watched file (SDS), not inline as shown here, so that they can change without a restart.

- A catch-all virtual host answers `421`.
- The machine listener trusts only the machine CA, and a network-level RBAC filter matches the exact SPIFFE ID before any HTTP is parsed.
- The people and machine CAs are never trusted on each other's port.
- The admin interface listens on a Unix socket only.

## Machine to machine

**In the cluster: ServiceAccount certificates.** `csi-driver-spiffe` mounts a short-lived certificate for the Pod's own ServiceAccount, such as `spiffe://axiom.lucasfehres.nl/ns/observability/sa/prometheus-grafana`. The private key stays in the node's memory. There is no shared secret to create, rotate or leak, and a caller without a valid certificate is stopped before HTTP, like people.

The caller has two options:

- Load the certificate itself (Prometheus and most Go services can).
- Use its own sidecar: `airlock.axiom.lucasfehres.nl/egress: "3100=loki-write.observability:9443"` makes Envoy listen on `127.0.0.1:3100` and add the mTLS. The app keeps speaking plain HTTP. There is no iptables interception.

> **Required cert-manager change.** By default cert-manager approves every request to every issuer. Anyone who can create a `CertificateRequest` could then ask for another workload's identity. Set `approveSignerNames` to `issuers.cert-manager.io/*` and `clusterissuers.cert-manager.io/letsencrypt`, so that only the SPIFFE approver handles the machine issuer. Setting `disableAutoApproval` instead would stop your Let's Encrypt renewals.

**Clients that can't use certificates: ServiceAccount tokens.** A projected token with audience `airlock:<namespace>/<workload>` and a 10 minute lifetime, checked by Envoy. This is a weaker level (`token`): it is a bearer credential and is checked after HTTP starts. The audience stops one service from replaying it to another.

**From outside the cluster:**

| Caller | Method |
| --- | --- |
| GitLab CI, Woodpecker | OIDC tokens where the CI supports them, bound to project and branch |
| NixOS hosts, such as Fluent Bit writing to Loki | A host certificate in agenix, `spiffe://axiom.lucasfehres.nl/host/<name>` |
| Chaos and spot clusters | Their own trust domain and CA, granted per group. Never the Axiom machine CA. |

Don't tell clusters apart by a token's `iss`. Axiom uses the default `https://kubernetes.default.svc.cluster.local`, and other clusters may use the same value. Bind each cluster to its own signing keys.

## Services outside the cluster

| Service | Approach |
| --- | --- |
| VMs managed in `nix/` (GitLab, Plane) | A NixOS module, `axiom.airlock`, runs the same Envoy config. The app binds to loopback, the firewall opens only 8443, and the `Endpoints` object points there. |
| Home network (Forgejo, Harbor, attic, qBittorrent, vrh) | A standalone Airlock Deployment in front. This is **weaker**: the last hop is plain HTTP, and anything on that network can go around it. |

## What not to put behind certificates

- **Vaultwarden, Harbor's registry, attic, S3, Forgejo Git access:** their native clients generally can't present a client certificate, and Vaultwarden is what you need when a YubiKey is lost.
- **Chrome on iOS** doesn't support client certificates. Safari on iOS needs the Yubico Authenticator app.
- **Non-HTTP ports**, such as DavMail's IMAP and SMTP. They need an explicit extra policy and stay as they are today.

## Cryptography

`docs/crypto.yaml` lists the algorithms we use, with the date by which it has to go. `ci-lint` compares it with the repository and fails on anything unlisted or overdue. `ci/crypto.sh --list` shows what is used where. The file also says what it doesn't cover yet, which is most of the cluster outside Airlock.

To see which keys people log in with, look for `people_keys` in that output. When an algorithm has to go, CI names everyone who still uses it, and they enrol again with a new key.

For Airlock:

- TLS 1.3 only. With TLS 1.2, Envoy accepted SHA-1 signatures from RSA keys.
- Key exchange is quantum safe (X25519 with ML-KEM-768) for clients that support it, with X25519 for the others.
- Certificates and YubiKey keys are **not** quantum safe. PIV on current YubiKeys has no quantum-safe signatures. That is a smaller risk: a signature can't be forged afterwards, while recorded traffic can be decrypted later.

## Alternatives

| Option | Verdict |
| --- | --- |
| Client certificates on a separate Traefik 3.8 Gateway | Least work, and good enough if you only care about people. Doesn't cover Pod-to-Pod traffic or machine identity, and every host on it shares one policy. **Take this if the full design feels like too much.** |
| Forward auth (the old Authentik setup) | Bypassed by connecting to the Pod directly. No hardware certificates before HTTP. |
| Istio ambient or Linkerd | Strong for machines, but a second mesh next to Cilium, and it doesn't handle YubiKeys or login levels. |
| SPIRE | The most complete workload identity, but another stateful service. The SPIFFE IDs here keep it possible later. |
| An own proxy in Rust | Removes Envoy, but puts home-made code on the security boundary. |

## Phases

Each phase is useful on its own.

| # | Build | Done when |
| --- | --- | --- |
| 0 | Local Envoy with a test CA, then a `whoami` Pod on the cluster | All tests below pass |
| 1 | **Built:** gateway, network lock, enrolment CLI, sidecar component, `whoami`, DavMail's web desktop (now on phase 2) | DavMail opens with the YubiKey only, and `10.67.3.4:14500` no longer answers |
| 2 | **Built:** Rauthy and the passkey level | DavMail opens with a passkey |
| 3 | SPIFFE driver, cert-manager approver change, `:9443`, `egress` | Two workloads talk with ServiceAccount identity |
| 4 | CRDs, controller, Kyverno injection, namespace floor | The hand-written config is gone |
| 5 | NixOS module for GitLab and Plane | Port 80 is closed on both VMs |

DavMail first because it is a remote desktop with your mail in it, reachable from every private network, and its manifests are plain YAML in this repo. Its web desktop is also published directly on two LoadBalancer addresses, which the lock closes.

### Choice of login server

| Option | Verdict |
| --- | --- |
| **Rauthy** | **Chosen.** Written in Rust, one small process, reads its clients from Git, and reports how you logged in. |
| Kanidm | Also Rust, but always leaves `amr` empty (checked in 1.12.4), so Airlock can't tell a passkey from a password. |
| Authelia | Reports the most detail (`hwk`, `pin`, `user`) and is configured from a file, but is written in Go. The fallback if `hardware-key` per app or TOTP is needed. |
| Pocket ID | Passkeys only, which fits, but is written in Go. |

### Tests for phase 0

1. **Passed locally.** No certificate, a certificate from the right CA without a pin, and a pinned key with a certificate from the wrong CA are all refused in the handshake, and the app gets no connection. So Envoy enforces the CA and the pin together. Also passed: a valid handshake without a request doesn't reach the app, an unexpected `Host` gets `421`, forged `X-Airlock-*` headers are replaced, and only the hardware CA is offered to the browser.
2. **Passed locally.** After a pin is removed, new connections fail without a restart, and a newly added pin works. On the machine port, only the exact ServiceAccount gets through.
3. **Passed on kind**, with a `NetworkPolicy`: another Pod reaches 8443 but not the app port, and does reach the app port when the policy is removed. **Passed on Axiom** with the Cilium policy: from Pods on both nodes, a copy of the app is reachable without the Airlock label and unreachable when created with it. Adding the label to a Pod that already runs took about 25 seconds to block it, so put the label in the Pod template.
4. **Passed on kind:** without the sidecar, the app is unreachable.
5. With Prometheus open in the same browser, DavMail still loads. _Unproven in Safari, Chrome and Firefox._
6. Cilium passes TLS through on the new Gateway while `internal-gateway` keeps working. **Passed on Axiom.**
7. A workload can't get a certificate for another ServiceAccount.
8. A real YubiKey, with PIN and touch. **Passed on Axiom** in Chrome on macOS, with the CA and the login key on one YubiKey. _Unproven in Safari._
9. **Passed locally**, with Rauthy, Chrome and a virtual passkey: only a passkey gets in. A password alone, a token without `mfa`, the wrong group, changed cookies, and requests from another site are refused without the app noticing. Renewal and WebSockets work. _Unproven in Safari and with a real passkey._

## Repository changes

- When the controller and injection arrive, add them to `flux/clusters/ci` as well. Now, CI deploys the test app itself: kind has no Cilium, so Traefik passes TLS through and a plain `NetworkPolicy` stands in for the network lock.
- `THREAT-MODEL.md`: add a surface for Airlock, including the vSwitch: `internal-gateway` also has `10.69.1.240`, and the Airlock gateway needs its own vSwitch address if clients there must reach protected apps. Invariant I2 (Jira passes Authentik) is already out of date, since Authentik is gone.

## Sources

- [Traefik: Gateway API mTLS issue](https://github.com/traefik/traefik/issues/11975) and [`tls.frontend` documentation](https://doc.traefik.io/traefik/reference/routing-configuration/kubernetes/gateway-api/)
- [Cilium: Gateway API, passthrough and the ingress identity](https://docs.cilium.io/en/stable/network/servicemesh/gateway-api/gateway-api/)
- [Kubernetes 1.37: Pod Certificates](https://kubernetes.io/blog/2026/08/28/kubernetes-v1-37-pod-certificates-and-cluster-trust-bundles/)
- [cert-manager: csi-driver-spiffe](https://cert-manager.io/docs/usage/csi-driver-spiffe/) and [its installation](https://cert-manager.io/docs/usage/csi-driver-spiffe/installation/)
- [Yubico: PIV attestation](https://developers.yubico.com/PIV/Introduction/PIV_attestation.html)
- [Rauthy](https://sebadob.github.io/rauthy/) and [Authelia: authentication method references](https://www.authelia.com/reference/guides/authentication-method-references/)
- [Envoy: TLS validation context](https://www.envoyproxy.io/docs/envoy/latest/api-v3/extensions/transport_sockets/tls/v3/common.proto) and [OAuth2 filter](https://envoyproxy.io/docs/envoy/latest/configuration/http/http_filters/oauth2_filter)
- [HTTP/2 connection coalescing](https://daniel.haxx.se/blog/2016/08/18/http2-connection-coalescing/)
- [Certificate support on iOS browsers](https://learn.microsoft.com/en-ie/Entra/Identity/Authentication/concept-certificate-based-authentication-mobile-ios)
