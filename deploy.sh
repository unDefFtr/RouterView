#!/bin/sh
set -eu
cd "$(dirname "$0")"
umask 077

fail() { echo "$*" >&2; exit 1; }
compose() { docker compose "$@"; }
start() { compose up -d --no-build --pull never --wait --wait-timeout 180; }
backup() {
    compose exec -T backend routerview-backend db backup \
        "/var/backups/routerview/routerview-$(date -u +%Y%m%dT%H%M%S).db"
}

case ${1:-} in
    install|source)
        domain=${2:-routerview.local}
        case "$domain" in *[!a-zA-Z0-9.-]*|-*|.*|*.) fail 'Expected a DNS hostname' ;; esac
        if [ ! -e .env ]; then
            version=$(grep '^ROUTERVIEW_VERSION=' .env.compose.example)
            [ "$1" != source ] || version=ROUTERVIEW_VERSION=
            (set -C; printf 'ROUTERVIEW_DOMAIN=%s\n%s\n' "$domain" "$version" > .env)
        fi
        ;;
    upgrade|up|admin|token) [ -f .env ] || fail 'Restore .env before continuing' ;;
    backup) backup; exit ;;
    logs) exec docker compose logs -f --tail=100 ;;
    status) exec docker compose ps ;;
    stop) exec docker compose stop caddy backend ;;
    *) fail 'Usage: sh deploy.sh {install [hostname]|source [hostname]|upgrade|up|stop|status|logs|backup|token|admin}' ;;
esac

# Let Compose resolve .env, shell overrides and optional OIDC files.
compose config --quiet
settings=$(compose config --environment)
setting() { printf '%s\n' "$settings" | sed -n "s/^$1=//p"; }
version=$(setting ROUTERVIEW_VERSION)
key=$(setting ROUTERVIEW_MASTER_KEY_SOURCE)
key=${key:-./secrets/routerview_master_key}
host=$(setting ROUTERVIEW_DOMAIN)
host=${host:-routerview.local}
[ -z "$(setting ROUTERVIEW_BACKEND_IMAGE)$(setting ROUTERVIEW_CADDY_IMAGE)" ] ||
    fail 'Replace the old image settings with one ROUTERVIEW_VERSION in .env'
if [ -n "$version" ]; then
    expected=$(grep '^ROUTERVIEW_VERSION=' .env.compose.example)
    [ "ROUTERVIEW_VERSION=$version" = "$expected" ] || fail "Use $expected with this release"
fi
case $1 in
    token)
        [ "$version" != 0.2.1 ] || fail 'The 0.2.1 images require offline setup. Run sh deploy.sh admin.'
        exec docker compose exec backend routerview-backend admin setup-token
        ;;
    install|source)
        [ -z "${2:-}" ] || [ "$host" = "$2" ] || fail 'Hostname differs from existing configuration'
        if [ "$1" = source ]; then
            [ -z "$version" ] || fail 'Clear ROUTERVIEW_VERSION for source builds'
        else
            [ -n "$version" ] || fail 'Set ROUTERVIEW_VERSION for published images'
        fi
        if [ ! -e "$key" ]; then
            [ "$key" = ./secrets/routerview_master_key ] || fail "Restore $key"
            volumes=$(compose volumes -q)
            [ -z "$volumes" ] || fail 'Existing deployment detected. Restore the original master key.'
            mkdir -p secrets
            chmod 0700 secrets
            (set -C; head -c 32 /dev/urandom > "$key")
            chmod 0444 "$key"
        fi
        ;;
esac
[ -f "$key" ] && [ "$(wc -c < "$key")" -eq 32 ] || fail "Expected a 32-byte master key at $key"
if [ "$1" = admin ]; then
    compose stop caddy backend
    compose run --rm --no-deps --pull never backend admin setup admin
elif [ "$1" != up ]; then
    if [ -n "$version" ]; then compose pull; else compose build; fi
fi
if [ "$1" = upgrade ]; then
    backup
    compose stop caddy backend
    offline() { compose run --rm -T --no-deps backend "$@"; }
    offline keys verify
    offline db check
    offline db migrate --backup-dir /var/backups/routerview
    offline db check
    offline keys verify
fi
start
if [ "$1" = install ] || [ "$1" = source ]; then
    compose cp caddy:/data/caddy/pki/authorities/local/root.crt ./routerview-local-ca.crt
    echo "Verify and trust routerview-local-ca.crt before visiting https://$host/"
    if [ "$version" = 0.2.1 ]; then
        echo 'For first setup run sh deploy.sh admin (stops both services to set the password).'
    else
        echo 'For first setup run sh deploy.sh token and enter the token in the browser.'
    fi
fi
