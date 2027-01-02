#!/usr/bin/env bash
# Create or rotate the fast-relay-secrets Secret without storing key material in git.
# Generates an ES256 (P-256) PKCS#8 signing key plus random admin, internal and
# PostgreSQL secrets, then applies the Secret to the target namespace.
set -euo pipefail

NAMESPACE="${NAMESPACE:-fast-relay}"
SECRET_NAME="${SECRET_NAME:-fast-relay-secrets}"

command -v kubectl >/dev/null 2>&1 || {
  printf 'kubectl is required\n' >&2
  exit 1
}

if kubectl -n "$NAMESPACE" get secret "$SECRET_NAME" >/dev/null 2>&1; then
  printf 'Secret %s/%s already exists; delete it or set SECRET_NAME to replace it\n' \
    "$NAMESPACE" "$SECRET_NAME" >&2
  exit 1
fi

workdir="$(mktemp -d)"
trap 'rm -rf "$workdir"' EXIT

if command -v fast-relay >/dev/null 2>&1; then
  fast-relay keygen signing-key --out "$workdir/signing-key.pem" >/dev/null
else
  command -v openssl >/dev/null 2>&1 || {
    printf 'either fast-relay or openssl is required to generate the signing key\n' >&2
    exit 1
  }
  openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 \
    -out "$workdir/signing-key.pem" 2>/dev/null
fi
chmod 600 "$workdir/signing-key.pem"

admin_secret="$(openssl rand -hex 24 2>/dev/null || head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
internal_secret="$(openssl rand -hex 32 2>/dev/null || head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')"
postgres_password="$(openssl rand -hex 24 2>/dev/null || head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"

kubectl create namespace "$NAMESPACE" --dry-run=client -o yaml | kubectl apply -f - >/dev/null

kubectl -n "$NAMESPACE" create secret generic "$SECRET_NAME" \
  --from-file=signing-key.pem="$workdir/signing-key.pem" \
  --from-literal=admin-secret="$admin_secret" \
  --from-literal=internal-secret="$internal_secret" \
  --from-literal=postgres-password="$postgres_password" \
  --dry-run=client -o yaml | kubectl apply -f - >/dev/null

printf 'Created Secret %s/%s\n' "$NAMESPACE" "$SECRET_NAME"
printf 'Read the admin secret with:\n'
printf "  kubectl -n %s get secret %s -o jsonpath='{.data.admin-secret}' | base64 -d\n" \
  "$NAMESPACE" "$SECRET_NAME"
