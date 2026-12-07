if [ -x /usr/local/bin/aws ]; then
  /usr/local/bin/aws --version
  exit 0
fi
case "$(uname -m)" in
  x86_64) arch=x86_64 ;;
  aarch64 | arm64) arch=aarch64 ;;
  *) echo "no AWS CLI build for $(uname -m)" >&2; exit 1 ;;
esac
apt_install unzip curl ca-certificates
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
curl -fsSL "https://awscli.amazonaws.com/awscli-exe-linux-$arch.zip" -o "$tmp/awscliv2.zip"
unzip -q "$tmp/awscliv2.zip" -d "$tmp"
"$tmp/aws/install"
/usr/local/bin/aws --version
echo 'configure with: aws configure'
