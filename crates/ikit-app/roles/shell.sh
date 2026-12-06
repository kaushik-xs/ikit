home=$(login_home)
[ -n "$home" ] && [ -d "$home" ] || { echo "no home folder for $IKIT_LOGIN_USER" >&2; exit 1; }
cat > "$home/.bash_aliases" <<'ALIASES'
# Written by ikit (host role shell).
# Git
alias gp='git pull'

# Caddy
alias caddyreload='sudo systemctl reload caddy'

# Docker
alias dc='docker compose'
alias dcd='docker compose down'
alias dcu='docker compose up -d'
alias dcl='docker compose logs -f'

# Misc
alias ll='ls -alF'
alias la='ls -A'
alias l='ls -CF'
ALIASES
line='if [ -f ~/.bash_aliases ]; then . ~/.bash_aliases; fi'
touch "$home/.bashrc"
grep -qxF "$line" "$home/.bashrc" || echo "$line" >> "$home/.bashrc"
chown "$IKIT_LOGIN_USER": "$home/.bash_aliases" "$home/.bashrc"
echo "aliases in $home/.bash_aliases (dc, dcu, dcd, dcl, gp, ll, ...)"
