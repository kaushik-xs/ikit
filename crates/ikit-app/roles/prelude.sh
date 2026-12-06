# Runs before every role, as root, under bash. ikit sets IKIT_LOGIN_USER (who logged in over
# SSH), IKIT_SSH_PORT (the port the session came in on, else the target's) and each param.
set -eu
# One stream, so a run's kept output reads in order.
exec 2>&1
export DEBIAN_FRONTEND=noninteractive
# SSH forwards the client's locale, which the host may not have.
export LANG=C.UTF-8 LC_ALL=C.UTF-8
unset LANGUAGE
command -v apt-get >/dev/null 2>&1 || { echo 'ikit host roles need a Debian or Ubuntu host (apt)' >&2; exit 78; }

# One role at a time per host.
mkdir -p /etc/ikit
exec 8>/etc/ikit/roles.lock
if command -v flock >/dev/null 2>&1 && ! flock -w 600 8; then
  echo 'another ikit run is setting up this host' >&2
  exit 75
fi

# apt waits for another apt (an edge install, unattended-upgrades) instead of failing.
apt_get() { apt-get -o DPkg::Lock::Timeout=600 -q -y "$@"; }
apt_fresh=0
apt_update() { [ "$apt_fresh" = 1 ] || { apt_get update; apt_fresh=1; }; }
apt_install() { apt_update; apt_get install --no-install-recommends "$@"; }

# The login user's home, for files that belong to them.
login_home() { getent passwd "$IKIT_LOGIN_USER" | cut -d: -f6; }
