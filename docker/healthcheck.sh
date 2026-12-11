#!/bin/sh
# Docker HEALTHCHECK probe (Dockerfile): port and host from UNSEENARR_BIND,
# so a custom bind port stays healthy. Health answers at the root even under
# a sub-path UNSEENARR_BASE_URL (crates/api/src/lib.rs), so no path is derived.
set -eu

bind="${UNSEENARR_BIND:-0.0.0.0:7979}"
port="${bind##*:}"
host="${bind%:*}"
case "$host" in
    '' | 0.0.0.0 | :: | \[::\] | '*')
        host=localhost
        ;;
esac

exec curl -fsS "http://${host}:${port}/api/v1/health"
