apt_install debconf-utils
echo 'ttf-mscorefonts-installer msttcorefonts/accepted-mscorefonts-eula boolean true' | debconf-set-selections
apt_install ttf-mscorefonts-installer fontconfig fonts-noto fonts-noto-cjk fonts-noto-color-emoji fonts-dejavu
fc-cache -f >/dev/null
echo 'installed: Microsoft core fonts, Noto (with CJK and emoji), DejaVu; font cache updated'
