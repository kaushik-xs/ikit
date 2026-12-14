#!/usr/bin/env bash
# Prints one generated value, with no newline: genvalue.sh <kind> <length>.
#
# The character-set kinds are `pass generate` from password-store
# (https://github.com/zx2c4/password-store, src/password-store.sh): read <length>
# characters of /dev/urandom filtered by `tr -dc` with LC_ALL=C, and fail when fewer came.
#   pass              [:punct:][:alnum:], pass's default CHARACTER_SET
#   pass-no-symbols   [:alnum:], `pass generate --no-symbols`
#   alnum             [:alnum:]
#   digits            [:digit:]
# The rest take <length> random bytes from openssl:
#   hex               openssl rand -hex <length>          (2 × length hex digits)
#   base64            openssl rand -base64 <length>
#   base64url         the same, with - and _ and no padding
#   uuid              uuidgen, lowercase (length ignored)
set -o nounset
umask 077

die() { printf '%s\n' "$*" >&2; exit 1; }

kind="${1:-}"
length="${2:-25}"
[[ $length =~ ^[0-9]+$ && $length -ge 1 && $length -le 256 ]] || die "length must be 1 to 256, not '$length'"

charset() {
	local characters="$1" pass
	# As pass does it: `read -n` stops after <length> characters.
	read -r -n "$length" pass < <(LC_ALL=C tr -dc "$characters" < /dev/urandom)
	[[ ${#pass} -eq $length ]] || die "could not generate a value from /dev/urandom"
	printf '%s' "$pass"
}

need_openssl() {
	command -v openssl > /dev/null || die "openssl is not installed on this machine: pick a pass or tr strategy"
}

case "$kind" in
	pass) charset '[:punct:][:alnum:]' ;;
	pass-no-symbols | alnum) charset '[:alnum:]' ;;
	digits) charset '[:digit:]' ;;
	hex)
		need_openssl
		openssl rand -hex "$length" | tr -d '\n'
		;;
	base64)
		need_openssl
		openssl rand -base64 "$length" | tr -d '\n'
		;;
	base64url)
		need_openssl
		openssl rand -base64 "$length" | tr -d '\n=' | tr '+/' '-_'
		;;
	uuid)
		if command -v uuidgen > /dev/null; then
			uuidgen | tr -d '\n' | tr '[:upper:]' '[:lower:]'
		elif [[ -r /proc/sys/kernel/random/uuid ]]; then
			tr -d '\n' < /proc/sys/kernel/random/uuid
		else
			die "neither uuidgen nor /proc/sys/kernel/random/uuid is here: pick another strategy"
		fi
		;;
	*) die "unknown kind '$kind'" ;;
esac
