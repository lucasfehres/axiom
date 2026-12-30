#!/usr/bin/env bash
# Tests apps that dial in to Airlock (docs/Airlock.md): a real one, with a software CA in place of the YubiKey, and a
# stand-in for the login site, as logging in there needs a passkey. Runs against ci/kind-up.sh's cluster. Needs Docker.
set -euo pipefail
cd "$(dirname "$0")"

ns=airlock-tunnels
domain=apps.internal.axiom.lucasfehres.nl
app=hello.$domain
gate=tunnel.internal.axiom.lucasfehres.nl
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

fail() {
    echo "FAIL: $*" >&2
    exit 1
}
base64url() {
    openssl base64 -A | tr '+/' '-_' | tr -d =
}

# cert <file> <name> <allow> [CA] [identity]: the same as `airlock provision` makes
cert() {
    local ca=${4:-ca} id=${5:-spiffe://tunnels.axiom.lucasfehres.nl/$2}
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 1 -subj "/CN=Airlock tunnel" \
        -CA "$tmp/$ca.pem" -CAkey "$tmp/$ca.key" -addext "basicConstraints=critical,CA:FALSE" \
        -addext "subjectAltName=DNS:$2.$domain,URI:$id,URI:airlock:allow?$3" -addext "extendedKeyUsage=clientAuth" \
        -keyout "$tmp/$1.key" -out "$tmp/$1.crt" 2>/dev/null
    cat "$tmp/$1.crt" "$tmp/$1.key" >"$tmp/$1.pem"
}
for name in ca other; do
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 1 -subj "/CN=$name" \
        -keyout "$tmp/$name.key" -out "$tmp/$name.pem" 2>/dev/null
done
cert hello hello group=family
cert closed closed "group=admin&user=someone"
cert impostor hello group=family other
cert person hello group=family ca spiffe://people.axiom.lucasfehres.nl/hello

# login <amr>: what the login site answers from now on
openssl genpkey -algorithm ed25519 -out "$tmp/jwt.key"
key=$(openssl pkey -in "$tmp/jwt.key" -pubout -outform DER | tail -c 32 | base64url)
login() {
    local now head body token
    now=$(date +%s)
    head=$(printf '{"alg":"EdDSA","kid":"ci","typ":"JWT"}' | base64url)
    body=$(jq -cj -n --argjson now "$now" --arg amr "$1" '{iss: "https://auth.lucasfehres.nl/auth/v1/",
        aud: "airlock-tunnels", iat: $now, exp: ($now + 3600), sub: "x", amr: ["pwd", $amr], groups: ["family", "x"],
        preferred_username: "lucasf"}' | base64url)
    printf '%s.%s' "$head" "$body" >"$tmp/unsigned"
    token=$head.$body.$(openssl pkeyutl -sign -rawin -inkey "$tmp/jwt.key" -in "$tmp/unsigned" | base64url)
    cat >"$tmp/login.conf" <<EOF
server {
    listen 8443 ssl;
    ssl_certificate /tls/tls.crt;
    ssl_certificate_key /tls/tls.key;
    default_type application/json;
    location = /auth/v1/oidc/certs { return 200 '{"keys":[{"kty":"OKP","crv":"Ed25519","alg":"EdDSA","kid":"ci","x":"$key"}]}'; }
    location = /auth/v1/oidc/token { return 200 '{"access_token":"access","id_token":"$token","token_type":"Bearer","expires_in":3600}'; }
}
EOF
    kubectl create configmap login -n rauthy --from-file=default.conf="$tmp/login.conf" --dry-run=client -o yaml |
        kubectl apply -f - >/dev/null
}

build() {
    docker build -q -t "airlock-$1:ci" --build-arg EXAMPLE=1 "${@:2}" ../../../airlock >/dev/null
    kind load docker-image "airlock-$1:ci" --name "${CI_KIND_CLUSTER:-axiom-ci}" >/dev/null 2>&1
}
build relay
build hello --target example

for name in "$ns" rauthy; do
    kubectl create namespace "$name" --dry-run=client -o yaml | kubectl apply -f - >/dev/null
done
login mfa
# the software CA, and the login site's CA, which cert-manager puts next to the relay's own certificate
kustomize build . |
    sed 's|/etc/ssl/certs/ca-certificates.crt|/etc/airlock/tls/ca.crt|' |
    yq -o=json -I=0 |
    jq -c --rawfile ca "$tmp/ca.pem" 'if .kind == "ConfigMap" and .metadata.name == "airlock-people"
        then .data["people-hardware.pem"] = $ca else . end' |
    kubectl apply -f - >/dev/null
kubectl wait -n "$ns" --for=condition=Ready certificate/airlock-tls --timeout=2m
kubectl wait -n rauthy --for=condition=Ready pod/login --timeout=2m
kubectl rollout status -n "$ns" deploy/relay --timeout=2m
kubectl get secret -n "$ns" airlock-tls -o json | jq -r '.data["ca.crt"] | @base64d' >"$tmp/server-ca.pem"

# Through Traefik, on the hostPort from ci/kind-config.yaml
request() {
    curl -s -m 10 --cacert "$tmp/server-ca.pem" -D "$tmp/headers" -o "$tmp/body" -w '%{http_code}' \
        --connect-to "::127.0.0.1:8443" "$@" || true
}
# dial <certificate>: prints the HTTP status, or 000 if the connection was refused
dial() {
    local args=()
    [ -n "$1" ] && args=(--cert "$tmp/$1.crt" --key "$tmp/$1.key")
    request --http1.1 -m 3 ${args[@]+"${args[@]}"} -H 'Connection: upgrade' -H 'Upgrade: airlock-tunnel' "https://$gate/tunnel"
}
for _ in $(seq 1 30); do
    [ "$(request "https://$app/")" = 302 ] && break
    sleep 2
done

# run <name>: an app in a Pod, which reaches Airlock from outside like any other, through the node's address
node=$(kubectl get nodes -o json | jq -r '.items[0].status.addresses[] | select(.type == "InternalIP") | .address')
run() {
    kubectl create secret generic "$1" -n "$ns" --from-file=tunnel.pem="$tmp/$1.pem" --from-file=ca.pem="$tmp/server-ca.pem" \
        --dry-run=client -o yaml | kubectl apply -f - >/dev/null
    jq -n --arg name "$1" --arg node "$node" --arg gate "$gate" '{apiVersion: "v1", kind: "Pod", metadata: {name: $name}, spec: {
        hostAliases: [{ip: $node, hostnames: [$gate]}],
        volumes: [{name: "tunnel", secret: {secretName: $name}}],
        containers: [{name: "hello", image: "airlock-hello:ci", imagePullPolicy: "Never", args: ["/tunnel/tunnel.pem"],
            env: [{name: "AIRLOCK_CA", value: "/tunnel/ca.pem"}, {name: "RUST_LOG", value: "info"}],
            volumeMounts: [{name: "tunnel", mountPath: "/tunnel"}]}]}}' | kubectl apply -n "$ns" -f - >/dev/null
    for _ in $(seq 1 30); do
        kubectl logs -n "$ns" "$1" 2>/dev/null | grep -q 'serving https' && return
        sleep 1
    done
    fail "$1 can't connect to Airlock"
}
run hello
run closed
echo "ok: apps can dial in"

[ "$(dial "")" = 000 ] || fail "a tunnel without a certificate isn't refused"
[ "$(dial impostor)" = 000 ] || fail "a certificate from another CA isn't refused"
[ "$(dial person)" = 000 ] || fail "a person's certificate can open a tunnel"
echo "ok: only a tunnel's certificate opens a tunnel"

# log_in <jar>: follows the login that Envoy starts, without the login site's page
log_in() {
    local location state callback
    [ "$(request -c "$1" "https://$app/page?x=1")" = 302 ] || fail "someone who isn't logged in isn't sent to the login site"
    location=$(sed -n 's/^location: //Ip' "$tmp/headers" | tr -d '\r')
    callback=$(jq -rn --arg l "$location" '$l | capture("redirect_uri=(?<u>[^&]+)").u | @urid')
    jq -e --arg u "$callback" '.[] | select(.id == "airlock-tunnels") | .redirect_uris | index([$u])' \
        ../../../flux/apps/authentication/rauthy/bootstrap/clients.json >/dev/null || fail "Rauthy doesn't know $callback"
    state=$(jq -rn --arg l "$location" '$l | capture("state=(?<s>[^&]+)").s')
    [ "$(request -b "$1" -c "$1" "$callback?code=x&state=$state")" = 302 ] || fail "logging in failed: $(cat "$tmp/body")"
    grep -qi "^location: https://$app/page?x=1" "$tmp/headers" || fail "the login doesn't return to the app"
}
grep -q 'Hello' "$tmp/body" && fail "the app answered someone who isn't logged in"
log_in "$tmp/jar"
[ "$(request -b "$tmp/jar" -H 'X-Airlock-User: root' -H 'X-Airlock-Groups: ["admin"]' "https://$app/")" = 200 ] || fail "can't open the app: $(cat "$tmp/body")"
grep -q '^Hello lucasf$' "$tmp/body" || fail "the app doesn't see who it is: $(cat "$tmp/body")"
grep -Eq 'cookie|authorization|x-airlock-groups|x-forwarded-client-cert' "$tmp/body" && fail "the app gets to see the login: $(cat "$tmp/body")"
echo "ok: someone who logged in gets in, and the app only sees their name"

[ "$(request -b "$tmp/jar" "https://closed.$domain/")" = 403 ] || fail "someone gets in without the group in the certificate"
[ "$(request -b "$tmp/jar" "https://absent.$domain/")" = 503 ] || fail "expected 503 for an app that isn't connected"
[ "$(request -b "$tmp/jar" -H "Origin: https://closed.$domain" "https://$app/")" = 403 ] || fail "another app can send requests with your login"
[ "$(request "https://$app/" -H 'Host: other.example')" = 421 ] || fail "expected 421 for another Host"
echo "ok: the certificate decides who gets in"

websocket=$(request -b "$tmp/jar" --http1.1 -m 3 -H 'Connection: Upgrade' -H 'Upgrade: websocket' -H 'Sec-WebSocket-Version: 13' \
    -H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==' "https://$app/echo")
[ "$websocket" = 101 ] || fail "WebSockets don't work: $websocket"
grep -qi '^sec-websocket-accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=' "$tmp/headers" || fail "a browser wouldn't accept the WebSocket"
echo "ok: WebSockets work"

# the app has to come back by itself
kubectl delete pod -n "$ns" -l app=relay --wait >/dev/null
kubectl rollout status -n "$ns" deploy/relay --timeout=2m >/dev/null
log_in_again() { log_in "$tmp/jar2" && [ "$(request -b "$tmp/jar2" "https://$app/")" = 200 ]; }
for i in $(seq 1 30); do
    [ "$(request "https://$app/")" = 302 ] && log_in_again && break
    [ "$i" = 30 ] && fail "the app doesn't reconnect after Airlock restarts"
    sleep 2
done
echo "ok: apps reconnect when Airlock restarts"

pin=$(openssl pkey -in "$tmp/hello.key" -pubout -outform DER | openssl dgst -sha256 -binary | openssl base64)
kubectl create configmap airlock-revoked -n "$ns" --from-literal=revoked.txt="$pin hello" --dry-run=client -o yaml | kubectl apply -f - >/dev/null
kubectl annotate pod -n "$ns" -l app=relay airlock-ci=revoked --overwrite >/dev/null
for i in $(seq 1 60); do
    [ "$(dial hello)" = 403 ] && break
    [ "$i" = 60 ] && fail "a revoked certificate still works"
    sleep 2
done
echo "ok: a certificate can be revoked"

# last, as it changes what the login site says
login otp
kubectl delete pod -n rauthy login --wait >/dev/null
kustomize build . | yq 'select(.kind == "Pod" and .metadata.name == "login")' | kubectl apply -f - >/dev/null
kubectl wait -n rauthy --for=condition=Ready pod/login --timeout=2m >/dev/null
for i in $(seq 1 10); do
    rm -f "$tmp/jar2"
    # in a subshell, as the sidecar can take a moment to find the new Pod
    (log_in "$tmp/jar2") 2>/dev/null && break
    [ "$i" = 10 ] && fail "can't log in after the login site changed"
    sleep 2
done
[ "$(request -b "$tmp/jar2" "https://$app/")" = 403 ] && grep -q RBAC "$tmp/body" || fail "someone gets in without a passkey"
echo "ok: a login without a passkey is refused"
