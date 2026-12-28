#!/usr/bin/env bash
# Tests Airlock (docs/Airlock.md) with software keys in place of YubiKeys. Runs against ci/kind-up.sh's cluster.
set -euo pipefail
cd "$(dirname "$0")"

ns=airlock-whoami
host=airlock-whoami.internal.axiom.lucasfehres.nl
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

# ca <name>, cert <name> <ca>
ca() {
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 1 -subj "/CN=$1" \
        -keyout "$tmp/$1.key" -out "$tmp/$1.pem" 2>/dev/null
}
cert() {
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 1 -subj "/CN=$1" \
        -CA "$tmp/$2.pem" -CAkey "$tmp/$2.key" -addext "basicConstraints=critical,CA:FALSE" \
        -addext "subjectAltName=URI:spiffe://people.axiom.lucasfehres.nl/$1" -addext "extendedKeyUsage=clientAuth" \
        -keyout "$tmp/$1.key" -out "$tmp/$1.pem" 2>/dev/null
}
pin() {
    openssl pkey -in "$tmp/$1.key" -pubout -outform DER | openssl dgst -sha256 -binary | openssl base64
}

# Prints the HTTP status, or 000 if there was no response. Through Traefik, on the hostPort from ci/kind-config.yaml.
status() {
    local args=()
    [ -n "${1:-}" ] && args=(--cert "$tmp/$1.pem" --key "$tmp/$1.key")
    shift || true
    curl -sk -m 5 -o "$tmp/body" -w '%{http_code}' --resolve "$host:8443:127.0.0.1" ${args[@]+"${args[@]}"} "$@" \
        "https://$host:8443/" || true
}
# number of requests that reached the app
requests() {
    kubectl logs -n "$ns" deploy/whoami -c whoami | grep -c ' - \[' || true
}
# expect_refused <description> <certificate>: the app must not notice, and an allowed key must still work around it
expect_refused() {
    local before got after
    before=$(requests)
    got=$(status "$2")
    after=$(requests)
    [ "$got" = 000 ] || fail "$1: expected the connection to be refused, got HTTP $got"
    [ "$before" = "$after" ] || fail "$1: a request reached the app"
    echo "ok: $1 is refused"
}
# wait_status <status> <certificate>: a ConfigMap update takes the kubelet up to about 90 seconds
wait_status() {
    for _ in $(seq 1 60); do
        [ "$(status "$2")" = "$1" ] && return
        sleep 2
    done
    fail "expected HTTP $1 for certificate '$2'"
}
# allow <certificate>: replaces everyone who has access
allow() {
    kubectl get configmap airlock-people -n "$ns" -o json |
        jq --rawfile ca "$tmp/people.pem" --arg pin "$(pin "$1")" '
            .data["people-hardware.pem"] = $ca
            | .data["people.yaml"] |= sub("- [A-Za-z0-9+/]{43}="; "- " + $pin)' |
        kubectl apply -f - >/dev/null
    # makes the kubelet look at its ConfigMaps now rather than within a minute
    kubectl annotate pod -n "$ns" -l app=whoami airlock-ci="$1" --overwrite >/dev/null
}

ca people
ca other
cert lucas people
cert stranger people
cert impostor other

kubectl create namespace "$ns" --dry-run=client -o yaml | kubectl apply -f - >/dev/null
kustomize build . | kubectl apply -f - >/dev/null
kubectl wait -n "$ns" --for=condition=Ready certificate/airlock-tls pod/client --timeout=2m
kubectl rollout status -n "$ns" deploy/whoami --timeout=2m
pod=$(kubectl get pod -n "$ns" -l app=whoami -o json | jq -r '.items[0].metadata.name')
ip=$(kubectl get pod -n "$ns" "$pod" -o json | jq -r '.status.podIP')

allow lucas
wait_status 200 lucas
grep -q 'X-Airlock-User: spiffe://people.axiom.lucasfehres.nl/lucas' "$tmp/body" || fail "the app doesn't see who it is"
echo "ok: an allowed key gets in"

expect_refused "no certificate" ""
expect_refused "a certificate from another CA" impostor
expect_refused "a certificate that isn't on the list" stranger
status lucas -H 'X-Airlock-User: root' >/dev/null
grep -q 'root' "$tmp/body" && fail "a client can set X-Airlock-User"
[ "$(status lucas -H 'Host: other.example')" = 421 ] || fail "expected 421 for another Host"
[ "$(status lucas)" = 200 ] || fail "the allowed key stopped working"

# what docs/crypto.yaml says, on the wire
tls() {
    openssl s_client -connect 127.0.0.1:8443 -servername "$host" -cert "$tmp/lucas.pem" -key "$tmp/lucas.key" "$@" </dev/null 2>&1 || true
}
grep -q 'TLSv1.3' <<<"$(tls -groups X25519MLKEM768)" || fail "the sidecar doesn't do quantum-safe key exchange"
grep -q 'Cipher is (NONE)' <<<"$(tls -tls1_2)" || fail "the sidecar still accepts TLS 1.2"
echo "ok: TLS 1.3 only, with quantum-safe key exchange"

# around the sidecar, from another Pod in the namespace. The sidecar's port shows that the Pod can be reached at all.
reach() {
    kubectl exec -n "$ns" client -- curl -sk -m 3 -o /dev/null -w '%{time_connect}' "$1://$ip:$2/" 2>/dev/null || true
}
[ "$(reach https 8443)" != 0.000000 ] || fail "the sidecar isn't reachable from another Pod"
[ "$(reach http 8080)" = 0.000000 ] || fail "the app is reachable around the sidecar"
echo "ok: the app can't be reached around the sidecar"

allow stranger
wait_status 200 stranger
expect_refused "a removed key" lucas
[ "$(kubectl get pod -n "$ns" "$pod" -o json | jq '[.status.initContainerStatuses[], .status.containerStatuses[]] | map(.restartCount) | add')" = 0 ] ||
    fail "the Pod restarted"
echo "ok: people can be added and removed without a restart"
