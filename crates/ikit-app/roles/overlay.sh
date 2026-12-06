# The private network the host joins, as picked for this target: zerotier or tailscale.
# Only installs and starts it; joining is a separate step (see the end of each).

install_zerotier() {
  if ! command -v zerotier-cli >/dev/null 2>&1; then
    apt_install curl gnupg ca-certificates
    curl -fsSL https://install.zerotier.com | bash
  fi
  systemctl enable zerotier-one >/dev/null 2>&1 || true
  systemctl start zerotier-one
  i=0
  until zerotier-cli info >/dev/null 2>&1; do
    i=$((i + 1))
    [ "$i" -le 10 ] || { echo 'zerotier-one did not come up' >&2; exit 1; }
    sleep 3
  done
  zerotier-cli info
  echo 'join a network with: ikit net zt join <network> --target <this target> --authorize'
}

install_tailscale() {
  if ! command -v tailscale >/dev/null 2>&1; then
    apt_install curl ca-certificates
    # Tailscale's Linux installer: adds its apt repository for this release and installs.
    curl -fsSL https://tailscale.com/install.sh | sh
  fi
  systemctl enable tailscaled >/dev/null 2>&1 || true
  systemctl start tailscaled
  i=0
  until [ -S /var/run/tailscale/tailscaled.sock ]; do
    i=$((i + 1))
    [ "$i" -le 10 ] || { echo 'tailscaled did not come up' >&2; exit 1; }
    sleep 2
  done
  tailscale version | head -1
  if tailscale status >/dev/null 2>&1; then
    echo 'already on a tailnet'
  else
    echo 'join a tailnet on the host with: sudo tailscale up (it prints a login link)'
  fi
}

case "$NETWORK" in
  zerotier)
    install_zerotier
    command -v tailscale >/dev/null 2>&1 && echo 'note: tailscale is installed too; ikit leaves it' || true
    ;;
  tailscale)
    install_tailscale
    command -v zerotier-cli >/dev/null 2>&1 && echo 'note: zerotier is installed too; ikit leaves it' || true
    ;;
  *) echo "NETWORK must be zerotier or tailscale, not '$NETWORK'" >&2; exit 1 ;;
esac
