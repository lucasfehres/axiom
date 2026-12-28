# Kubernetes

## Unfortunately manually applied CRDs

```sh
kubectl apply -k 'github.com/kubernetes-sigs/container-object-storage-interface//?ref=v0.2.2'
```

## Registry credentials

```sh
kubectl create secret docker-registry regcred -n atlassian --docker-server=registry.axiom.lucasfehres.nl --docker-username='robot$rke2-axiom' --docker-password=PASSWORD
```

## Manually created cluster secrets

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: cloudflare-api-token-secret
    namespace: cert-manager
type: Opaque
stringData:
    api-token: <API Token>
```

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: axiom-cloudflare-api-key
    namespace: kube-system
type: Opaque
stringData:
    apiKey: <API Token>
```

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: axiom-authentik-secrets
    namespace: authentik
type: Opaque
stringData:
    secret-key: <openssl rand -base64 32>
```

Rauthy, the login site for Airlock. Its database also needs `axiom-cnpg-s3-creds` in the namespace `rauthy`, as above. Keep a copy of `ENC_KEYS` outside the cluster: without it, a restored database is useless. The e-mail address and password are for the first account, and only used while the database is empty.

```sh
id=$(openssl rand -hex 4)
kubectl create secret generic rauthy-secrets -n rauthy \
    --from-literal=ENC_KEYS="$id/$(openssl rand -base64 32)" \
    --from-literal=ENC_KEY_ACTIVE="$id" \
    --from-literal=HQL_SECRET_RAFT="$(openssl rand -hex 32)" \
    --from-literal=HQL_SECRET_API="$(openssl rand -hex 32)" \
    --from-literal=BOOTSTRAP_ADMIN_EMAIL=<your e-mail address> \
    --from-literal=BOOTSTRAP_ADMIN_PASSWORD_PLAIN="$(openssl rand -hex 16)"
```

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: axiom-telegrambot-alertmanager
    namespace: observability
type: Opaque
stringData:
    token: <Telegram BotFather HTTP token>
    deadmanssnitch: <Dead Man's Snitch webhook>
```

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: axiom-bitwarden-installation-credentials
    namespace: vaultwarden
type: Opaque
stringData:
    id: <Bitwarden selfhosting installation ID>
    key: <Bitwarden selfhosting installation key>
```

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: cloud-credentials
    namespace: velero
data:
    cloud: <see below>
```

(contents of cloud key)

```toml
[default]
aws_access_key_id=...
aws_secret_access_key=...
```

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: axiom-cnpg-s3-creds
    namespace: authentik
stringData:
    ACCESS_KEY_ID: <S3 access key ID>
    ACCESS_SECRET_KEY: <S3 secret access key>
```

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: axiom-cnpg-s3-creds
    namespace: vaultwarden
stringData:
    ACCESS_KEY_ID: <S3 access key ID>
    ACCESS_SECRET_KEY: <S3 secret access key>
```

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: axiom-cnpg-s3-creds
    namespace: atlassian
stringData:
    ACCESS_KEY_ID: <S3 access key ID>
    ACCESS_SECRET_KEY: <S3 secret access key>
```

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: axiom-cnpg-s3-creds
    namespace: harbor
stringData:
    ACCESS_KEY_ID: <S3 access key ID>
    ACCESS_SECRET_KEY: <S3 secret access key>
```

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: axiom-cnpg-s3-creds
    namespace: ejbca
stringData:
    ACCESS_KEY_ID: <S3 access key ID>
    ACCESS_SECRET_KEY: <S3 secret access key>
```

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: axiom-cnpg-b2-creds
    namespace: authentik
stringData:
    ACCESS_KEY_ID: <B2 access key ID>
    ACCESS_SECRET_KEY: <B2 secret access key>
```

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: axiom-cnpg-b2-creds
    namespace: vaultwarden
stringData:
    ACCESS_KEY_ID: <B2 access key ID>
    ACCESS_SECRET_KEY: <B2 secret access key>
```

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: axiom-cnpg-b2-creds
    namespace: atlassian
stringData:
    ACCESS_KEY_ID: <B2 access key ID>
    ACCESS_SECRET_KEY: <B2 secret access key>
```

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: axiom-cnpg-b2-creds
    namespace: harbor
stringData:
    ACCESS_KEY_ID: <B2 access key ID>
    ACCESS_SECRET_KEY: <B2 secret access key>
```

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: axiom-cnpg-b2-creds
    namespace: ejbca
stringData:
    ACCESS_KEY_ID: <B2 access key ID>
    ACCESS_SECRET_KEY: <B2 secret access key>
```

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: axiom-thanos-objstore-config
    namespace: observability
data:
    thanos.yaml: <see below>
```

(contents of the objectStorageConfig)

```yaml
type: s3
config:
    bucket: thanos
    endpoint: ams3.digitaloceanspaces.com
    access_key: XXX
    secret_key: XXX
```

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: axiom-s3-creds
    namespace: observability
stringData:
    ACCESS_KEY_ID: <S3 access key ID>
    ACCESS_SECRET_KEY: <S3 secret access key>
```

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: ztnet-nextauth
    namespace: zerotier
stringData:
    NEXTAUTH_SECRET: "some secret"
```

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: operator-oauth
    namespace: tailscale
stringData:
    client_id: ""
    client_secret: ""
```

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: tailscale-axiom-vpn-auth
    namespace: kube-system
stringData:
    client-id: ""
    client-secret: ""
```

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: axiom-forgejo
    namespace: woodpecker
stringData:
    WOODPECKER_FORGEJO_CLIENT: ""
    WOODPECKER_FORGEJO_SECRET: ""
```

(axiom-woodpecker must be installed where there are agent deployments)

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: axiom-woodpecker
    namespace: woodpecker-agent
stringData:
    WOODPECKER_AGENT_SECRET: ""
```

```yaml
apiVersion: v1
kind: Secret
metadata:
    name: axiom-s3-creds
    namespace: freshrss
stringData:
    ACCESS_KEY_ID: <S3 access key ID>
    ACCESS_SECRET_KEY: <S3 secret access key>
```
