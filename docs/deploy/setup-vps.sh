#!/usr/bin/env bash
# Usage: sudo bash setup-vps.sh example.com admin@example.com
set -euo pipefail

DOMAIN="${1:?usage: setup-vps.sh DOMAIN EMAIL}"
EMAIL="${2:?usage: setup-vps.sh DOMAIN EMAIL}"
REPO="https://github.com/Belvist/ear-search.git"
APP_DIR="/opt/ear-search"

export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq docker.io docker-compose-plugin nginx certbot python3-certbot-nginx git curl
systemctl enable --now docker nginx

if [ ! -d "$APP_DIR/.git" ]; then
  git clone "$REPO" "$APP_DIR"
else
  git -C "$APP_DIR" pull --ff-only
fi
cd "$APP_DIR"
docker compose up -d --build

cat > /etc/nginx/sites-available/ear-search <<EOF
server {
    listen 80;
    server_name $DOMAIN;

    location / {
        proxy_pass http://127.0.0.1:8080;
        proxy_http_version 1.1;
        proxy_set_header Host \$host;
        proxy_set_header X-Real-IP \$remote_addr;
        proxy_set_header X-Forwarded-For \$proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto \$scheme;
        proxy_read_timeout 60s;
    }
}
EOF
ln -sf /etc/nginx/sites-available/ear-search /etc/nginx/sites-enabled/ear-search
rm -f /etc/nginx/sites-enabled/default
nginx -t
systemctl reload nginx

if [[ "$DOMAIN" =~ ^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "IP mode: HTTPS certificate skipped (no domain name)"
  echo "DEPLOYED=http://$DOMAIN/health"
  curl -fsS "http://$DOMAIN/health"
else
  certbot --nginx -d "$DOMAIN" --non-interactive --agree-tos -m "$EMAIL" --redirect
  echo "DEPLOYED=https://$DOMAIN/health"
  curl -fsS "https://$DOMAIN/health"
fi
