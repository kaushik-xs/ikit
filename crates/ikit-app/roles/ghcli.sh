if ! command -v gh >/dev/null 2>&1; then
  apt_install curl ca-certificates
  mkdir -p -m 755 /usr/share/keyrings
  curl -fsSL https://cli.github.com/packages/githubcli-archive-keyring.gpg \
    -o /usr/share/keyrings/githubcli-archive-keyring.gpg
  chmod 644 /usr/share/keyrings/githubcli-archive-keyring.gpg
  echo "deb [arch=$(dpkg --print-architecture) signed-by=/usr/share/keyrings/githubcli-archive-keyring.gpg] https://cli.github.com/packages stable main" \
    > /etc/apt/sources.list.d/github-cli.list
  apt_fresh=0
  apt_install gh
fi
gh --version | head -1
echo 'authenticate with: gh auth login'
