if ! command -v rclone >/dev/null 2>&1; then
  apt_install curl unzip ca-certificates
  curl -fsSL https://rclone.org/install.sh | bash
fi
rclone version | head -1
echo 'configure with: rclone config'
