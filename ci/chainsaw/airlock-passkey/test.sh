#!/usr/bin/env bash
# Tests Airlock's passkey level (docs/Airlock.md) up to the login page. Logging in needs a browser and a passkey, which
# this doesn't have. Runs against ci/kind-up.sh's cluster.
set -euo pipefail
cd "$(dirname "$0")"

ns=airlock-whoami-passkey
app=airlock-passkey.internal.axiom.lucasfehres.nl
auth=auth.lucasfehres.nl
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

fail() {
    echo "FAIL: $*" >&2
    exit 1
}
# Prints the HTTP status. Through Traefik, on the hostPort from ci/kind-config.yaml.
status() {
    local url=$1
    shift
    curl -s -m 5 --cacert "$tmp/ca.pem" -D "$tmp/headers" -o "$tmp/body" -w '%{http_code}' \
        --connect-to "::127.0.0.1:8443" "$@" "$url" || true
}
requests() {
    kubectl logs -n "$ns" deploy/whoami -c whoami | grep -c ' - \[' || true
}
# expect <description> <status> <url> [curl arguments]: and the app must not notice
expect() {
    local what=$1 want=$2 url=$3 before got
    shift 3
    before=$(requests)
    got=$(status "$url" "$@")
    [ "$got" = "$want" ] || fail "$what: expected HTTP $want, got $got"
    [ "$before" = "$(requests)" ] || fail "$what: a request reached the app"
    echo "ok: $what gets a $want"
}

for name in "$ns" rauthy; do
    kubectl create namespace "$name" --dry-run=client -o yaml | kubectl apply -f - >/dev/null
done
# the same as docs/Kubernetes.md
id=$(openssl rand -hex 4)
kubectl create secret generic rauthy-secrets -n rauthy --dry-run=client -o yaml \
    --from-literal=ENC_KEYS="$id/$(openssl rand -base64 32)" --from-literal=ENC_KEY_ACTIVE="$id" \
    --from-literal=HQL_SECRET_RAFT="$(openssl rand -hex 32)" --from-literal=HQL_SECRET_API="$(openssl rand -hex 32)" \
    --from-literal=BOOTSTRAP_ADMIN_EMAIL=ci@example.com --from-literal=BOOTSTRAP_ADMIN_PASSWORD_PLAIN="$(openssl rand -hex 16)" | kubectl apply -f - >/dev/null
# the login site's certificate comes from the CI CA, which cert-manager puts next to the app's own certificate
kustomize build . | sed 's|/etc/ssl/certs/ca-certificates.crt|/etc/airlock/tls/ca.crt|' | kubectl apply -f - >/dev/null
kubectl wait -n "$ns" --for=condition=Ready certificate/airlock-tls --timeout=2m
kubectl wait -n rauthy --for=condition=Ready cluster.postgresql.cnpg.io/rauthy-postgres --timeout=4m
kubectl rollout status -n rauthy statefulset/rauthy --timeout=3m
kubectl rollout status -n "$ns" deploy/whoami --timeout=2m
kubectl get secret -n "$ns" airlock-tls -o json | jq -r '.data["ca.crt"] | @base64d' >"$tmp/ca.pem"

for _ in $(seq 1 30); do
    [ "$(status "https://$auth/auth/v1/health")" = 200 ] && break
    sleep 2
done
[ "$(status "https://$auth/auth/v1/.well-known/openid-configuration")" = 200 ] || fail "the login site doesn't work"
[ "$(jq -r .issuer "$tmp/body")" = "$(yq -r '.. | select(has("issuer")) | .issuer' ../../../flux/apps/utilities/airlock-whoami-passkey/envoy.yaml)" ] ||
    fail "the sidecar expects another issuer than the login site's"
echo "ok: the login site works"
[ "$(kubectl exec -n rauthy rauthy-postgres-1 -c postgres -- psql -d app -Atc 'select count(*) from users')" -ge 1 ] ||
    fail "the accounts aren't in Postgres"
echo "ok: the accounts are in Postgres"

expect "someone who isn't logged in" 302 "https://$app/"
grep -qi "^location: https://$auth/auth/v1/oidc/authorize?.*code_challenge_method=S256" "$tmp/headers" ||
    fail "the redirect doesn't go to the login site with PKCE"
login=$(sed -n 's/^location: //Ip' "$tmp/headers" | tr -d '\r')
[ "$(status "$login")" = 200 ] || fail "the login site doesn't know this app or its callback address"
echo "ok: the login page opens for this app"

expect "a script" 401 "https://$app/" -H 'sec-fetch-mode: cors'
expect "a request from another site" 403 "https://$app/" -H 'Origin: https://other.internal.axiom.lucasfehres.nl'
expect "a made-up token" 302 "https://$app/" -H 'Authorization: Bearer eyJhbGciOiJub25lIn0.eyJhbXIiOlsibWZhIl19.'
expect "a made-up cookie" 302 "https://$app/" -H 'Cookie: __Host-airlock-token=x; __Host-airlock-expires=9999999999; __Host-airlock-hmac=x'
expect "another hostname" 421 "https://$app/" -H 'Host: other.example'
