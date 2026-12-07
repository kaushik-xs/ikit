if ! command -v docker >/dev/null 2>&1 || ! docker compose version >/dev/null 2>&1; then
  apt_install ca-certificates curl
  install -m 0755 -d /etc/apt/keyrings
  . /etc/os-release
  curl -fsSL "https://download.docker.com/linux/$ID/gpg" -o /etc/apt/keyrings/docker.asc
  chmod a+r /etc/apt/keyrings/docker.asc
  cat > /etc/apt/sources.list.d/docker.sources <<SRC
Types: deb
URIs: https://download.docker.com/linux/$ID
Suites: ${UBUNTU_CODENAME:-$VERSION_CODENAME}
Components: stable
Signed-By: /etc/apt/keyrings/docker.asc
SRC
  apt_fresh=0
  apt_install docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-compose-plugin
fi

# Cap container logs (Docker's json-file driver keeps everything otherwise). Keys already in
# daemon.json stay; only the log settings are set.
mkdir -p /etc/docker
apt_install jq
conf=/etc/docker/daemon.json
[ -s "$conf" ] || echo '{}' > "$conf"
jq --arg size "$LOG_MAX_SIZE" --arg files "$LOG_MAX_FILE" \
  '."log-driver" = (."log-driver" // "json-file")
   | ."log-opts" = ((."log-opts" // {}) + {"max-size": $size, "max-file": $files})' \
  "$conf" > "$conf.ikit-new"
if cmp -s "$conf" "$conf.ikit-new"; then
  rm -f "$conf.ikit-new"
else
  mv "$conf.ikit-new" "$conf"
  echo "log caps set in $conf: max-size $LOG_MAX_SIZE, max-file $LOG_MAX_FILE (new containers get them)"
  changed=1
fi

systemctl enable docker >/dev/null 2>&1 || true
if [ "${changed:-0}" = 1 ] && systemctl is-active --quiet docker; then
  systemctl restart docker
else
  systemctl start docker
fi

if [ -n "$IKIT_LOGIN_USER" ] && [ "$IKIT_LOGIN_USER" != root ]; then
  usermod -aG docker "$IKIT_LOGIN_USER"
  echo "$IKIT_LOGIN_USER is in the docker group (from its next login)"
fi

cron=/etc/cron.d/ikit-docker-prune
if [ "$NIGHTLY_PRUNE" = yes ]; then
  echo '0 23 * * * root /usr/bin/docker system prune -af >/var/log/ikit-docker-prune.log 2>&1' > "$cron"
  echo 'nightly docker system prune -af at 23:00'
else
  rm -f "$cron"
fi
docker version --format 'docker {{.Server.Version}}'
docker compose version
