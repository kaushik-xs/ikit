apt_install ufw
# SSH first, on the port this session came in on, so enabling the firewall can't lock ikit out.
port=${IKIT_SSH_PORT:-22}
ufw allow "$port/tcp" comment 'ssh (ikit)'
ufw allow 80/tcp comment 'http (ikit)'
ufw allow 443/tcp comment 'https (ikit)'
# ZeroTier's direct paths, when the host is on a ZeroTier network.
if command -v zerotier-cli >/dev/null 2>&1; then
  ufw allow 9993/udp comment 'zerotier (ikit)'
fi
# Tailscale's direct (peer-to-peer) connections, when it's installed.
if command -v tailscale >/dev/null 2>&1; then
  ufw allow 41641/udp comment 'tailscale (ikit)'
fi
for p in $(echo "$EXTRA_PORTS" | tr ',' ' '); do
  ufw allow "$p" comment 'extra (ikit)'
done
ufw default deny incoming
ufw default allow outgoing
ufw --force enable
ufw status verbose
echo 'note: ports Docker publishes bypass ufw (Docker writes its own iptables rules)'
