#!/usr/bin/env bash
# Sends a request with a known trace ID through Traefik, and looks for it in Tempo and in the access log
set -euo pipefail

trace=$(openssl rand -hex 16)
url="http://127.0.0.1:8080/ci-tracing?token=ci-secret"
header="traceparent: 00-$trace-$(openssl rand -hex 8)-01"

# the route may not be there yet
for _ in $(seq 1 30); do
    body=$(curl -s -H 'Host: tracing.ci.test' -H "$header" "$url" || true)
    grep -q "$trace" <<<"$body" && break
    sleep 1
done
grep -qi "^traceparent: 00-$trace" <<<"$body" || { echo "Traefik didn't pass the trace on to the app: $body" >&2; exit 1; }

for _ in $(seq 1 45); do
    found=$(kubectl get --raw "/api/v1/namespaces/observability/services/tempo:3200/proxy/api/v2/traces/$trace" 2>/dev/null || true)
    grep -q 'ci-tracing' <<<"$found" && break
    sleep 1
done
grep -q 'ci-tracing' <<<"$found" || { echo "the trace didn't arrive in Tempo: $found" >&2; exit 1; }

# Grafana finds the trace with this exact text (derivedFields in the kube-prometheus-stack values)
log=$(kubectl logs -n kube-system daemonset/traefik --since=5m | grep "\"TraceId\":\"$trace\"" || true)
[ -n "$log" ] || { echo "the access log doesn't have the trace ID" >&2; exit 1; }

# neither may keep what is in the query of a URL
if grep -q 'ci-secret' <<<"$found$log"; then
    echo "the trace or the access log contains the query of the URL" >&2
    exit 1
fi
