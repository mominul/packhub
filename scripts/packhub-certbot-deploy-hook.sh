#!/usr/bin/env bash
set -euo pipefail

# Runs only after a certificate was actually renewed.
docker exec "${PACKHUB_NGINX_CONTAINER:-packhub_nginx}" nginx -s reload
