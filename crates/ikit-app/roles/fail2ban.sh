apt_install fail2ban

# The Caddy jails need Caddy's JSON access logs; without them fail2ban would not start.
caddy_jails=false
case "$CADDY_JAILS" in
  yes) caddy_jails=true ;;
  auto) ls /var/log/caddy/*.access.log >/dev/null 2>&1 && caddy_jails=true ;;
esac

port=${IKIT_SSH_PORT:-22}
new=/etc/fail2ban/jail.local.ikit-new
cat > "$new" <<JAIL
# Written by ikit (host role fail2ban); changes here are replaced on its next run.
[DEFAULT]
bantime  = 1h
findtime = 10m
maxretry = 5
banaction = iptables-multiport
backend = polling
ignoreip = 127.0.0.1/8 ::1 172.17.0.0/16 $IGNORE_IP

[recidive]
enabled   = true
logpath   = /var/log/fail2ban.log
bantime   = 1w
findtime  = 1d
maxretry  = 5

[sshd]
enabled  = true
port     = $port
backend  = systemd
maxretry = 5
bantime  = 1h

# DOS / burst traffic (API requests only; static assets excluded in the filter)
[caddy-dos]
enabled  = $caddy_jails
port     = http,https
filter   = caddy-dos
logpath  = /var/log/caddy/*.access.log
findtime = 60s
maxretry = 500
bantime  = 5m

# 404 scanners
[caddy-404]
enabled  = $caddy_jails
port     = http,https
filter   = caddy-404
logpath  = /var/log/caddy/*.access.log
findtime = 5m
maxretry = 50
bantime  = 30m

# abuse / auth / rate limit
[caddy-abuse]
enabled  = $caddy_jails
port     = http,https
filter   = caddy-abuse
logpath  = /var/log/caddy/*.log
findtime = 10m
maxretry = 300
bantime  = 2h
JAIL

cat > /etc/fail2ban/filter.d/caddy-dos.conf <<'F'
[Definition]
failregex = ^.*"remote_ip":"<HOST>"
ignoreregex = "uri":"[^"]*\.(js|css|woff2?|ttf|eot|svg|png|jpe?g|gif|ico|webp|map|json|txt|xml|pdf)(\?[^"]*)?",
F
cat > /etc/fail2ban/filter.d/caddy-404.conf <<'F'
[Definition]
failregex = ^.*"status":404.*"remote_ip":"<HOST>"
            ^.*"remote_ip":"<HOST>".*"status":404
ignoreregex =
F
cat > /etc/fail2ban/filter.d/caddy-abuse.conf <<'F'
[Definition]
failregex = ^.*"status":(401|403|429).*"remote_ip":"<HOST>"
            ^.*"remote_ip":"<HOST>".*"status":(401|403|429)
ignoreregex =
F

changed=0
if ! cmp -s "$new" /etc/fail2ban/jail.local; then
  mv "$new" /etc/fail2ban/jail.local
  changed=1
else
  rm -f "$new"
fi

# A Makefile for mass unbans in the login user's home: cd ~/fail2ban && make help
home=$(login_home)
if [ -n "$home" ] && [ -d "$home" ]; then
  mkdir -p "$home/fail2ban"
  cat > "$home/fail2ban/Makefile" <<'MK'
# Written by ikit (host role fail2ban). On the host: cd ~/fail2ban && make help
F2B ?= sudo fail2ban-client

.DEFAULT_GOAL := help
.PHONY: help status list-bans unban-all

help:
	@echo "fail2ban: manual mass unban (clears bans; jails stay enabled)"
	@echo "  make unban-all   unban every IP from every jail"
	@echo "  make list-bans   banned IPs per jail"
	@echo "  make status      fail2ban-client status"

status:
	$(F2B) status

list-bans:
	@for jail in $$($(F2B) status | sed -n 's/.*Jail list:[[:space:]]*//p' | tr ',' ' '); do \
	  echo "=== $$jail ==="; $(F2B) status "$$jail" | grep -E 'Currently banned|Banned IP list' || true; \
	done

unban-all:
	$(F2B) unban --all
MK
  chown -R "$IKIT_LOGIN_USER": "$home/fail2ban"
fi

systemctl enable fail2ban >/dev/null 2>&1 || true
if [ "$changed" = 1 ]; then systemctl restart fail2ban; else systemctl start fail2ban; fi
# The server takes a moment to open its socket; fail if it never does.
i=0
until fail2ban-client ping >/dev/null 2>&1; do
  i=$((i + 1))
  if [ "$i" -gt 20 ]; then
    echo 'fail2ban did not start:' >&2
    journalctl -u fail2ban -n 20 --no-pager >&2 || true
    exit 1
  fi
  sleep 1
done
echo "fail2ban: sshd on port $port, recidive, caddy jails $caddy_jails"
fail2ban-client status | sed -n 's/.*Jail list:/jails:/p'
