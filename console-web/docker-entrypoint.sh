#!/bin/sh
set -eu

DIRECTOR_UPSTREAM="${DIRECTOR_UPSTREAM:-http://fast-relay-director:8080}"
case "$DIRECTOR_UPSTREAM" in
  http://*|https://*) ;;
  *)
    printf 'DIRECTOR_UPSTREAM must be an http(s) URL, got %s\n' "$DIRECTOR_UPSTREAM" >&2
    exit 1
    ;;
esac

export DIRECTOR_UPSTREAM
sed "s|\${DIRECTOR_UPSTREAM}|${DIRECTOR_UPSTREAM}|g" \
  /etc/nginx/nginx.conf.template > /tmp/nginx.conf
exec nginx -c /tmp/nginx.conf -g 'daemon off;'
