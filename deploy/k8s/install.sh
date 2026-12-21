#!/usr/bin/env bash
# One-command Helm deployment for PasteSpan Relay.
# Usage:
#   ./install.sh relay.example.com
# Env: PASTESPAN_ADMIN_TOKEN (optional, generated if omitted),
#      PASTESPAN_RELAY_VERSION (default 0.2.0), NAMESPACE (default pastespan-relay),
#      STORAGE_CLASS, INGRESS_CLASS,
#      CERT_MANAGER_ISSUER (enables cert-manager ClusterIssuer annotation).
set -euo pipefail
cd "$(dirname "$0")"

DOMAIN="${1:-${DOMAIN:-}}"
if [[ -z "$DOMAIN" ]]; then
  echo "Usage: ./install.sh <public-domain>" >&2
  exit 2
fi
if ! command -v helm >/dev/null 2>&1; then
  echo "ERROR: helm is required." >&2
  exit 2
fi

VERSION="${PASTESPAN_RELAY_VERSION:-0.2.0}"
NAMESPACE="${NAMESPACE:-pastespan-relay}"
TOKEN="${PASTESPAN_ADMIN_TOKEN:-}"
if [[ -z "$TOKEN" ]]; then
  if command -v openssl >/dev/null 2>&1; then
    TOKEN="$(openssl rand -hex 32)"
  else
    TOKEN="$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')"
  fi
fi
if [[ ${#TOKEN} -lt 16 ]]; then
  echo "ERROR: admin token must be at least 16 characters." >&2
  exit 2
fi

args=(
  upgrade --install pastespan-relay ./helm/pastespan-relay
  --namespace "$NAMESPACE" --create-namespace
  --set "domain=$DOMAIN"
  --set "adminToken=$TOKEN"
  --set "image.tag=$VERSION"
  --set "ingress.tls.secretName=pastespan-relay-tls"
)
if [[ -n "${STORAGE_CLASS:-}" ]]; then
  args+=(--set "persistence.storageClass=$STORAGE_CLASS")
fi
if [[ -n "${INGRESS_CLASS:-}" ]]; then
  args+=(--set "ingress.className=$INGRESS_CLASS")
fi
if [[ -n "${CERT_MANAGER_ISSUER:-}" ]]; then
  args+=(
    --set "ingress.certManager.enabled=true"
    --set "ingress.certManager.issuerName=$CERT_MANAGER_ISSUER"
  )
fi

helm "${args[@]}"
cat <<EOF

PasteSpan Relay ${VERSION} installed in namespace ${NAMESPACE}.

Admin URL:   https://${DOMAIN}/admin
Admin token: ${TOKEN}
(Keep this token private; it is stored in the chart Secret.)

Check rollout:
  kubectl -n ${NAMESPACE} rollout status deployment/pastespan-relay
  kubectl -n ${NAMESPACE} logs deployment/pastespan-relay

Ensure DNS for ${DOMAIN} points to your Ingress load balancer, then follow docs/PAIRING.md.
EOF
