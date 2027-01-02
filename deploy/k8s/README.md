# Kubernetes (Kustomize) deployment

Production-oriented manifests for running `fast-relay` as a highly available
cluster: a single PostgreSQL 16 primary, two stateless Directors behind one
Service, three Cells with graceful drain before shutdown, and the Console Web UI
serving `/ui/` and reverse-proxying the Director API.

Chinese documentation: [README.zh-CN.md](./README.zh-CN.md).

## Topology

| Workload | Kind | Replicas | Notes |
| --- | --- | --- | --- |
| `postgres` | StatefulSet + headless Service | 1 | PostgreSQL 16, PVC via `volumeClaimTemplates`, `pg_isready` probes. Replace with a managed/HA database in production. |
| `director` | Deployment + Service + PDB | 2 | Stateless, shared PostgreSQL, signing key and internal secret. Service: `fast-relay-director:8080`, PDB `minAvailable: 1`. |
| `cell` | StatefulSet + headless Service + PDB | 3 | `cell-0`..`cell-2`; PDB `minAvailable: 2`; `/readyz` and `/healthz` probes; `preStop` drains the Cell through the Director before SIGTERM. |
| `console-web` | Deployment + Service | 1 | nginx serving the Vite bundle at `/ui/` and proxying `/v1/`, `/healthz`, `/readyz`, `/metrics` to `DIRECTOR_UPSTREAM` (default `http://fast-relay-director:8080`). |

Every component runs as a non-root user with a read-only root filesystem where
possible, drops all Linux capabilities, and uses `RuntimeDefault` seccomp.

## Layout

```text
Dockerfile                 multi-stage Rust build -> minimal non-root runtime (fast-relay + curl)
.dockerignore
console-web/Dockerfile     Vite build -> nginx runtime
console-web/nginx.conf     SPA at /ui/ and Director reverse proxy (${DIRECTOR_UPSTREAM})
console-web/docker-entrypoint.sh
deploy/k8s/base/           namespace, ConfigMap, secret template, PG, Director, Cell, Console Web
deploy/k8s/overlays/dev/   base + NodePort exposure (30080 console, 30800 director, 30201-30203 cells)
deploy/k8s/overlays/demo/  dev + echo target, 6 HostAgents, mux/raw traffic and pairing seed Job
deploy/k8s/scripts/        create-secrets.sh helper
```

## Prerequisites

- Kubernetes 1.27+ with `kubectl` (its built-in `kubectl kustomize` is enough).
- A default `StorageClass` for the PostgreSQL PVC. If your cluster has none, patch
  `volumeClaimTemplates[0].spec.storageClassName` in `base/postgres.yaml` or an
  overlay.
- A container runtime that can load the two images built below.

## Build the images

```sh
docker build -t fast-relay:dev .
docker build -t console-web:dev console-web/
```

If the cluster runs elsewhere, push them to your registry and override the image
names/tags with a Kustomize overlay (`images:`), never by editing `base/`.

## Secrets (never commit real key material)

`fast-relay-secrets` must contain four keys:

| Key | Purpose |
| --- | --- |
| `signing-key.pem` | ES256 (P-256) PKCS#8 private key shared by every Director. Required with PostgreSQL. |
| `admin-secret` | Operator secret accepted as `x-fast-relay-admin-secret` (and by the Cell `preStop` drain hook). |
| `internal-secret` | Shared secret authenticating Director <-> Cell internal calls. |
| `postgres-password` | Password for the `relay` PostgreSQL user; the Directors build `DATABASE_URL` from it. |

`base/secret.example.yaml` and `overlays/dev/secret.env.example` are
**example/dev-only** templates with obvious placeholder values. They are not
part of the kustomization and applying them as-is will not start a working
Director.

Create the real Secret out of band; `deploy/k8s/scripts/create-secrets.sh`
generates a fresh signing key and random secrets:

```sh
# Uses fast-relay keygen (or openssl) and kubectl; refuses to overwrite an existing Secret.
deploy/k8s/scripts/create-secrets.sh
```

Or do it manually:

```sh
fast-relay keygen signing-key --out signing-key.pem
kubectl create namespace fast-relay
kubectl -n fast-relay create secret generic fast-relay-secrets \
  --from-file=signing-key.pem=signing-key.pem \
  --from-literal=admin-secret="$(openssl rand -hex 24)" \
  --from-literal=internal-secret="$(openssl rand -hex 32)" \
  --from-literal=postgres-password="$(openssl rand -hex 24)"
```

Read the admin secret later with:

```sh
kubectl -n fast-relay get secret fast-relay-secrets -o jsonpath='{.data.admin-secret}' | base64 -d
```

**Production notes.** Generate the signing key offline and keep a backup; losing
it invalidates every host/client token. To rotate keys, put the old key in a
file, set `FAST_RELAY_VERIFY_KEY_PATHS` on every Director while old tokens are
valid, then roll Directors and Cells before removing the old key. Prefer an
external secret manager (Sealed Secrets, External Secrets, Vault) over a manual
`kubectl create secret`. The example templates in git are only placeholders.

## Deploy the base + dev overlay

```sh
kubectl apply -k deploy/k8s/overlays/dev
kubectl -n fast-relay rollout status statefulset/postgres
kubectl -n fast-relay rollout status deployment/director
kubectl -n fast-relay rollout status statefulset/cell
kubectl -n fast-relay rollout status deployment/console-web
```

The `dev` overlay exposes:

- Console Web (also proxies `/v1/`, `/healthz`, `/readyz`, `/metrics`):
  `http://<node>:30080/ui/`
- Director API directly: `http://<node>:30800`
- Per-Cell WebSocket endpoints: `http://<node>:30201`, `30202`, `30203`
  (one NodePort Service per StatefulSet pod, selected with
  `statefulset.kubernetes.io/pod-name`).

Cells default to advertising their headless DNS URL
(`ws://cell-N.fast-relay-cell-headless.<namespace>.svc.cluster.local:8080`),
which works for Hosts and Dialers inside the cluster. To serve external Hosts
or Dialers, set `CELL_ADVERTISE_HOST` (optionally `CELL_ADVERTISE_PORT_BASE`,
default `30201`) on the Cell StatefulSet in a **cluster-specific overlay kept
outside this repository**:

```yaml
# Example local overlay patch (replace <NODE_HOST> with a reachable name/IP):
patches:
  - target:
      kind: StatefulSet
      name: cell
    patch: |-
      - op: add
        path: /spec/template/spec/containers/0/env/-
        value: { name: CELL_ADVERTISE_HOST, value: "<NODE_HOST>" }
```

`CELL_ADVERTISE_HOST` is combined with `CELL_ADVERTISE_PORT_BASE` (default
`30201`) plus the StatefulSet ordinal, so `cell-0/1/2` advertise
`ws://<NODE_HOST>:30201`, `:30202` and `:30203`. Keep NodePorts and cluster
addresses out of the public repo.

## Optional demo overlay

`overlays/demo` builds on `overlays/dev` and adds a self-contained demo without
touching `base/`:

- `demo-echo`: TCP echo target used by the demo Hosts.
- `demo-host`: StatefulSet of 6 HostAgents exposing the six demo endpoints to
  the Director-placed Cells (two per Cell).
- `demo-traffic`: issues client tokens from the shared signing key, starts six
  multiplexed and six raw dialers, and keeps persistent echo traffic running
  so splices stay active.
- `demo-pairing-seed`: one-shot Job that creates paired Hosts, active Clients,
  one revoked Client, used invites and two pending 24h invites (idempotent on a
  fresh database; skips if devices already exist).

```sh
kubectl apply -k deploy/k8s/overlays/demo
kubectl -n fast-relay wait --for=condition=complete job/demo-pairing-seed --timeout=180s
```

Do not deploy the demo overlay to production.

## Health, readiness and rolling updates

- **Director**: `readinessProbe: GET /readyz` (PostgreSQL reachable),
  `livenessProbe: GET /healthz`, PDB `minAvailable: 1`, RollingUpdate
  `maxUnavailable: 0`.
- **Cell**: `readinessProbe: GET /readyz` (JWKS verifier ready and not draining),
  `livenessProbe: GET /healthz`, PDB `minAvailable: 2`,
  `terminationGracePeriodSeconds: 60`.
- **Cell preStop drain**: before Kubernetes sends SIGTERM, the Cell calls
  `POST http://fast-relay-director:8080/v1/admin/cells/${CELL_ID}/drain` with
  `x-fast-relay-admin-secret` and `{"grace_ms": <CELL_DRAIN_GRACE_MS>}`, then
  waits `CELL_DRAIN_WAIT_SECONDS` (defaults 15s / 12s from the ConfigMap).
  During that window `/readyz` returns non-ready, newly moved Hosts reconnect to
  other Cells, and existing splices finish or are closed with code 4002 at the
  drain deadline. Tune both values together and keep
  `terminationGracePeriodSeconds` comfortably larger than the wait.

## Verify

```sh
kubectl -n fast-relay get pods,svc,endpoints,pdb
kubectl -n fast-relay logs -l app.kubernetes.io/component=cell --tail=50

ADMIN_SECRET="$(kubectl -n fast-relay get secret fast-relay-secrets -o jsonpath='{.data.admin-secret}' | base64 -d)"
curl -fsS http://<node>:30080/ui/ | head
curl -fsS -H "x-fast-relay-admin-secret: ${ADMIN_SECRET}" http://<node>:30080/v1/admin/status
curl -fsS -H "x-fast-relay-admin-secret: ${ADMIN_SECRET}" http://<node>:30080/v1/admin/devices
curl -fsS -H "x-fast-relay-admin-secret: ${ADMIN_SECRET}" http://<node>:30080/v1/admin/pair/invites
```

Expected: `postgres-0` running, two ready Directors with two Service endpoints,
`cell-0`/`cell-1`/`cell-2` ready, `console-web` ready, three healthy Cells in
`/v1/admin/status`, and active splices/leases > 0 once Hosts and Dialers are
connected.

## Production checklist

- Replace the example secrets with real generated values and manage them outside
  git (External Secrets / Sealed Secrets / Vault).
- Pin images by digest and configure `imagePullSecrets` if pulling from a private
  registry.
- Run PostgreSQL as a managed or replicated service with backups; keep the
  single-replica StatefulSet only for dev/demo.
- Provide TLS (cert-manager or ingress/terminating proxy) and update
  `FAST_RELAY_CORS_ORIGINS` to the real console origins only.
- Ensure cluster clocks are NTP-synchronized well inside `cell_timeout_ms`.
- Spread Director/Cell replicas across nodes/zones and add NetworkPolicies.
- Do not expose the PostgreSQL or internal Cell ports outside the cluster.
- Do not deploy `overlays/demo` in production.

## Troubleshooting

```sh
kubectl -n fast-relay describe pod -l app.kubernetes.io/component=director
kubectl -n fast-relay logs -l app.kubernetes.io/component=director --tail=100
kubectl -n fast-relay get events --sort-by=.lastTimestamp | tail -30
kubectl -n fast-relay port-forward svc/fast-relay-director 8080:8080
```
