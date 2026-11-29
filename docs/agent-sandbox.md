# Run Anvil with Kubernetes Agent Sandbox

Install the Agent Sandbox v1.0.12 controller and its `agents.x-k8s.io/v1beta1`
`Sandbox` CRD. Run `anvild` inside the cluster with the namespace-scoped Role
bound to its service account. `deploy/agent-sandbox` is a Kustomize base with
the daemon, Role, binding, cluster-internal Service, and SQLite PVC. Build
the OCI images with `nix build --no-link .#anvil-daemon-image .#anvil-sandbox-image`.
Set both image references to immutable registry artifacts in the consuming
overlay and provision the namespace's `anvild-master-key` Secret with an
`ANVIL_SECRET_KEY` key. Keep the Service cluster-internal; the operator API
does not provide its own authentication. For operator bootstrap, use an
authorized port-forward to the Service. Adjust the advertised URL if the
overlay renames the Service.

Set the following environment on `anvild`:

| Variable | Value |
|---|---|
| `ANVIL_SANDBOX` | `agent-sandbox` |
| `ANVIL_SANDBOX_NAMESPACE` | Namespace with the Role and binding |
| `ANVIL_SANDBOX_IMAGE` | Registry reference or digest for the sandbox image |
| `ANVIL_BIND` | Address reachable by the daemon's Kubernetes Service, e.g. `0.0.0.0:8788` |
| `ANVIL_ADVERTISE_URL` | In-cluster URL of that Service, reachable by sandbox pods |
| `ANVIL_SECRET_KEY` | Provision through a Kubernetes Secret, as for local deployments |
| `ANVIL_SHARED_NIX_CLAIM` | Optional namespace-local PVC containing `/nix`, already bootstrapped and served by a Nix daemon |

Use a persistent `ANVIL_DB` and a default StorageClass that supports
`ReadWriteOnce` claims. With `ANVIL_SHARED_NIX_CLAIM`, workers mount `store` and
`var/nix/daemon-socket` from the claim read-only. The Nix daemon and workers
must share a node to use the same Unix socket; the Addrspace local PVC binds
them to its node. Without a shared claim, sandbox nodes must provide both
paths on the host. The daemon reaches OpenCode over the controller-created
service; agents signal back through `ANVIL_ADVERTISE_URL`.

Anvil creates a PVC for the workspace. Recreating the Sandbox on retry keeps
that claim and provisions fresh launch inputs. Deleting the Sandbox after
terminal grace also removes the backing pod, service, and launch Secret;
the workspace claim is retained for operator recovery and can be removed
separately. Launch files are mounted read-only, so credential files supplied
this way must be refreshed by the operator before retries if they expire.

`just agent-sandbox-smoke` uses a disposable Kind cluster and a dedicated
kubeconfig. It checks real controller readiness, an OpenCode session and
prompt/wait cycle against an in-cluster model fixture, shared Nix access,
completion signaling to an in-cluster daemon, credential replacement,
workspace persistence, and terminal teardown. It needs no model subscription.
Run it explicitly for Kubernetes lifecycle changes. The fast development loop
uses `just ci-check` and `just sandbox-smoke`, and regular SDLC CI does not
launch Kind. Render the deployment without a cluster with
`kubectl kustomize deploy/agent-sandbox`.
