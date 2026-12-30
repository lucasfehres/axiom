# CI

Three layers, all driven by `just` recipes inside the Nix shell (`shell.nix`), so a CI provider only has to provide Nix and Docker:

| Recipe | Layer | What it does |
| --- | --- | --- |
| `just ci-lint` | 1 | `flux build` every Kustomization in `flux/clusters/*/`, `kubeconform` the output, `kyverno test` (`ci/kyverno-tests/`), and check the cryptography in use against `docs/crypto.yaml` (`ci/crypto.sh`) |
| `just ci-kind-up` | 2 | Creates a kind cluster, installs the hand-applied CRDs and Flux, and reconciles `flux/clusters/ci` |
| `just ci-test` | 3 | Runs the Chainsaw tests in `ci/chainsaw/` against that cluster |
| `just ci-kind-down` | | Deletes the kind cluster |
| `just airlock-test` | | Lints and tests the Rust CLI, relay and client library in `airlock/`, in its own shell: `nix-shell airlock/shell.nix --run 'just airlock-test'` |

Run them locally the same way: `nix-shell --run 'just ci-lint'`. `ci-kind-up` needs Docker and, unless `CI_GIT_URL`/`CI_GIT_REF`/`CI_GIT_COMMIT` are set, reconciles your current branch from `origin`, so push it first. The repo must be readable without credentials, since the CI GitRepository has no `secretRef`.

## The CI cluster (`flux/clusters/ci`)

A small subset of the production cluster that runs on kind: cert-manager, Kyverno (plus policies), Traefik and Tempo. Everything that needs hardware or credentials (Rook-Ceph and its dependents, Liqo, kilo, Tailscale, external-dns, Velero, ZeroTier, the `*-endpoint` apps) is left out. It reuses the production workload directories, so it exercises the real manifests. CI-only resources live in `flux/infrastructure/ci/` (the `rook-ceph` namespace the Kyverno policy needs, `observability` for Tempo, and a self-signed ClusterIssuer replacing `letsencrypt`).

`ci/chainsaw/airlock/` deploys Airlock's test app from `flux/apps/utilities/airlock-whoami` (see `docs/Airlock.md`) with software keys instead of YubiKeys. Production uses Cilium for its gateway and network policy, which kind doesn't have, so the test replaces those with Traefik and a `NetworkPolicy`; `flux/infrastructure/airlock` itself is only linted. Traefik's passthrough depends on the TLSRoute CRD, so this also catches Gateway API upgrades that break it.

`ci/chainsaw/airlock-passkey/` does the same for the passkey level: the login site from `flux/apps/authentication/rauthy` with the test app from `flux/apps/utilities/airlock-whoami-passkey`. It stops at the login page, as logging in needs a browser and a passkey. The login site's database runs on CloudNativePG as in production, but on kind's own storage and without backups.

`ci/chainsaw/airlock-tunnels/` tests apps that dial in (`flux/apps/utilities/airlock-tunnels`). It builds the relay and an example app from `airlock/` with Docker, loads them into kind, and logs in for real, with nginx and self-made tokens as the login site. It shares the namespace `rauthy` with `airlock-passkey`, so it doesn't run at the same time as other tests.

`ci/chainsaw/tracing/` sends a request through Traefik and looks for its trace in Tempo and its ID in the access log, neither of which may contain the URL's query. Airlock's traces and the Grafana links between traces and logs aren't tested.

**Keep it updated.** When a component that is part of the CI cluster is renamed, moved or gets different `dependsOn`, change `flux/clusters/ci` and the Chainsaw tests with it. When you add a component that can run on kind, consider adding it.

## Ceph (`ci-ceph.yaml`, heavier, separate workflow)

`just ci-kind-up-ceph` and `just ci-test-ceph` deploy the real Rook-Ceph manifests on top of the CI cluster and test them. It runs in its own workflow, on PRs touching Rook, CloudNativePG, Kyverno or CI files, weekly, and on demand, as it needs several GB of RAM and about 15-25 minutes.

- `ci/ceph-host-prepare.sh` attaches a sparse file (12G) as a loop device with `sudo losetup` and loads the `rbd` kernel module. The loop device replaces the production `/dev/sdb`. `kind-up.sh` passes its name to Flux in the `ci-ceph` ConfigMap, which is substituted into the `CephCluster` patch.
- `flux/clusters/ci-ceph/` holds the operator, `CephCluster` and object store (the production directories plus patches: no Prometheus monitoring, the CI node and the loop device). `flux/clusters/ci-ceph-block/` holds block storage, and is only applied when the host has the `rbd` module (`ci/.ceph-block`); otherwise the block tests are skipped with a warning.
- Tests: `ci/chainsaw-ceph/` (cluster health, the Kyverno patch on the real OSD Deployment, an S3 round trip with the COSI user) and `ci/chainsaw-ceph-block/` (a PVC on `rook-ceph-block`, a CloudNativePG cluster on it).
- Not covered: COSI bucket provisioning (the COSI controller isn't deployed, like production), Velero, snapshots, and the barman plugin.
- Needs sudo, so locally it changes your host (a loop device and a file under `/var/tmp`); `just ci-kind-down` undoes both.

## Porting to GitLab

Only `.github/workflows/ci.yaml` and `ci-ceph.yaml` are provider specific. The Ceph job needs a runner with `sudo`, Docker and enough memory. For GitLab, write a `.gitlab-ci.yml` with two jobs that run the same commands:

- `lint`: image `nixos/nix`, script `nix-shell --run 'just ci-lint'`
- `integration`: same image, but the runner must expose Docker (a DinD service or a mounted socket); script `just ci-kind-up`, `just ci-test`, and `just ci-kind-down` in `after_script`

Map the environment the GitHub workflow sets for the integration job: `CI_GIT_URL` (`$CI_REPOSITORY_URL` without credentials), `CI_GIT_REF` (`$CI_COMMIT_REF_NAME`) and `CI_GIT_COMMIT` (`$CI_COMMIT_SHA`). Note that GitLab sets its own `CI_*` variables, so check none of the names above clash. On a runner without internet access, mirror the Helm repositories and the image registries.
