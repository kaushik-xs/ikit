if [ -n "$WEBHOOK_VERSION" ]; then
  apt_install --allow-downgrades --allow-change-held-packages "webhook=$WEBHOOK_VERSION"
  apt-mark hold webhook
else
  apt_install webhook
fi
webhook -version 2>/dev/null || dpkg-query -W webhook
