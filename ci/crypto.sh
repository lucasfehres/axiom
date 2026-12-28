#!/usr/bin/env bash
# Compares the cryptography that the repository uses with docs/crypto.yaml. Needs no cluster.
set -euo pipefail
shopt -s inherit_errexit
cd "$(dirname "${BASH_SOURCE[0]}")/.."

inventory=docs/crypto.yaml
people=flux/components/airlock/people.yaml
people_keys=flux/components/airlock/people-keys
today=${CRYPTO_TODAY:-$(date +%F)}
failed=0
fail() {
    echo "crypto: $*" >&2
    failed=1
}

# Prints a public key's pin, as in people.yaml
pin() {
    openssl pkey -pubin -in "$1" -outform DER | openssl dgst -sha256 -binary | openssl base64
}

# Prints a line for everything that is used: <section of the inventory> <algorithm> <file>
used() {
    local file

    # Settings that are missing are Envoy's defaults, which change between versions, so those are "unset" and fail.
    # A minimum version below the maximum allows both, and possibly more in between.
    while read -r file; do
        yq -o=json -I=0 "$file" | jq -r --arg file "$file" '
            .. | objects | select((."@type"? // "") | endswith("streamTlsContext"))
            | .common_tls_context.tls_params as $p
            | "tls_versions \($p.tls_minimum_protocol_version // "unset")",
              "tls_versions \($p.tls_maximum_protocol_version // "unset")",
              "tls_key_exchange \(($p.ecdh_curves // ["unset"])[])",
              "tls_signatures \(($p.signature_algorithms // ["unset"])[])"
            | "\(.) \($file)"'
    done < <(git grep -lE 'stream[T]lsContext' -- 'flux/*.yaml')

    while read -r file; do
        yq -o=json -I=0 'select(.kind == "Certificate")' "$file" | jq -r --arg file "$file" '
            (.spec.privateKey // {}) as $k | ($k.algorithm // "RSA") as $a
            | "certificate_keys \($a)\(if $a == "Ed25519" then "" else "-\($k.size // {RSA: 2048, ECDSA: 256}[$a])" end) \($file)"'
    done < <(git grep -lE '^kind: Certificate$' -- 'flux/*.yaml' 'ci/*.yaml')

    while read -r file; do
        openssl pkey -pubin -in "$file" -noout -text | awk -v file="$file" '
            /Public-Key:/ { gsub(/[^0-9]/, ""); bits = $0 }
            /^Modulus:/ { type = "RSA" }
            /^ASN1 OID:/ { type = "ECDSA" }
            END { print "people_keys", (type ? type : "unknown") "-" bits, file }'
    done < <(git ls-files -- "$people_keys")

    # a file can hold several certificates
    while read -r file; do
        openssl crl2pkcs7 -nocrl -certfile "$file" | openssl pkcs7 -print_certs -text -noout | awk -v file="$file" '
            /^ {8}Signature Algorithm:/ { print "certificate_signatures", $3, file }
            /Public Key Algorithm:/ { type = $4 }
            /Public-Key:/ {
                gsub(/[^0-9]/, "")
                print "certificate_keys", (type == "rsaEncryption" ? "RSA" : type == "id-ecPublicKey" ? "ECDSA" : type) "-" $0, file
            }'
    done < <(git grep -l -e '-----BEGIN CERTIFICATE-----' -- '*.pem' '*.crt' ':!airlock/testdata')
}

found=$(used | sort -u)
[ -n "$found" ] || fail "found no cryptography at all, so this script is broken"

while read -r section algorithm file; do
    entry=$(section=$section algorithm=$algorithm yq -o=json -I=0 'explode(.) | .[strenv(section)][strenv(algorithm)]' "$inventory")
    if [ "$entry" = null ]; then
        fail "$file uses $algorithm, which isn't in $section in $inventory"
        continue
    fi
    remove_by=$(jq -r '.remove_by // "9999"' <<<"$entry")
    deprecated_after=$(jq -r '.deprecated_after // "9999"' <<<"$entry")
    if [[ "$today" > "$remove_by" ]]; then
        fail "$file uses $algorithm ($section), which had to be gone by $remove_by"
    elif [[ "$today" > "$deprecated_after" ]]; then
        echo "::warning::$file uses $algorithm ($section), deprecated since $deprecated_after"
    fi
done <<<"$found"

# a pin is only a hash, so without its public key we wouldn't know what it is
declare -A pins=()
while read -r file; do
    key=$(pin "$file")
    pins[$key]=1
    grep -qF -e "- $key" "$people" || fail "$file isn't in $people, so remove it"
done < <(git ls-files -- "$people_keys")
while read -r key; do
    # the placeholder, which no key matches
    [ "$key" = AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA= ] && continue
    [ -n "${pins[$key]:-}" ] || fail "$people lets in $key, but its public key isn't in $people_keys"
done < <(yq -o=json "$people" | jq -r '.. | objects | .verify_certificate_spki // empty | .[]')

while read -r section algorithm; do
    # these are what people may enrol, whether or not anyone did
    [ "$section" = people_keys ] && continue
    grep -q "^$section $algorithm " <<<"$found" || fail "nothing uses $algorithm anymore, remove it from $section in $inventory"
done < <(yq -o=json -I=0 'explode(.)' "$inventory" | jq -r 'to_entries[] | select(.value | type == "object") | .key as $s | .value | keys[] | "\($s) \(.)"')

if [ "${1:-}" = --list ]; then
    column -t <<<"$found"
fi
exit "$failed"
