#!/bin/bash
# Builds the LinuxAI ISO. Must run on Arch Linux as root (build.sh runs it in a container for you).
#   SRC=<repo checkout>  OUT=<output dir>  WORK=<scratch dir>
set -euo pipefail
SRC=${SRC:-/src}; OUT=${OUT:-/out}; WORK=${WORK:-/work}
VERSION=${LINUXAI_VERSION:-0.1.0}

if [ -n "${EXTRA_CA:-}" ] && [ -f "$EXTRA_CA" ]; then   # only for networks that intercept TLS
    cp "$EXTRA_CA" /etc/ca-certificates/trust-source/anchors/extra.crt && update-ca-trust
fi
pacman -Syu --noconfirm --needed archiso rust python python-pip grub >/dev/null

echo "==> building linuxai-core"
export CARGO_TARGET_DIR="$WORK/target" CARGO_HTTP_CAINFO=/etc/ssl/certs/ca-certificates.crt
cargo build --release --locked --manifest-path "$SRC/core/Cargo.toml"

echo "==> assembling profile"
PROFILE="$WORK/profile"
rm -rf "$PROFILE" && cp -r /usr/share/archiso/configs/releng "$PROFILE"
cp -a "$SRC/image/airootfs/." "$PROFILE/airootfs/"
grep -v '^#' "$SRC/image/packages.extra" >> "$PROFILE/packages.x86_64"
install -Dm755 "$WORK/target/release/linuxai-core" "$PROFILE/airootfs/usr/local/bin/linuxai-core"

# Quickshell (the always-on layer) rebuilt against the Qt this image ships. Arch's binary can lag a Qt update, and then
# warns it "is likely to cause crashes" (boot test, 2026-11-30: built against Qt 6.12.0, Qt was 6.12.1). Built from
# Arch's own PKGBUILD at a pinned commit, served from a local repo listed ahead of Arch's so the image installs this
# build. The source comes from git at the release's commit, not the tarball the PKGBUILD names: the project's server
# packs that anew, and on 2026-12-25 its checksum and folder name had changed with the same files inside.
echo "==> quickshell, against this Qt"
QS_COMMIT=341378af3c7a59abd642842b61a2831f89220ae9   # Arch packaging, quickshell 0.3.2-1
QS_SOURCE=4f508be500dea6e5732cc3d50382a0048b17e7b1   # quickshell v0.3.2 (signed tag)
pacman -S --noconfirm --needed base-devel git >/dev/null
id builder >/dev/null 2>&1 || useradd -m builder
rm -rf "$WORK/quickshell" "$WORK/localrepo" && mkdir -p "$WORK/localrepo"
git clone -q https://gitlab.archlinux.org/archlinux/packaging/packages/quickshell.git "$WORK/quickshell"
git -C "$WORK/quickshell" checkout -q "$QS_COMMIT"
# shellcheck disable=SC1091,SC2154
pacman -S --noconfirm --needed $(cd "$WORK/quickshell" && source PKGBUILD && printf '%s\n' "${depends[@]}" "${makedepends[@]}" | grep -v '\.so$') >/dev/null
sed -i 's/^pkgrel=.*/&.1/' "$WORK/quickshell/PKGBUILD"   # 0.3.2-1.1: ours, newer than Arch's 0.3.2-1
sed -i -e "s|^source=.*|source=(\"git+\$url.git#commit=$QS_SOURCE\")|" -e "s|^sha256sums=.*|sha256sums=('SKIP')|" "$WORK/quickshell/PKGBUILD"
grep -q "^source=.*#commit=$QS_SOURCE" "$WORK/quickshell/PKGBUILD"
chown -R builder "$WORK/quickshell"
(cd "$WORK/quickshell" && runuser -u builder -- makepkg --noconfirm --nocheck -f >/dev/null)
cp "$WORK"/quickshell/quickshell-*.pkg.tar.zst "$WORK/localrepo/"
repo-add -q "$WORK/localrepo/linuxai-local.db.tar.gz" "$WORK"/localrepo/*.pkg.tar.zst
sed -i "0,/^\[core\]/s##[linuxai-local]\nSigLevel = Optional TrustAll\nServer = file://$WORK/localrepo\n\n[core]#" "$PROFILE/pacman.conf"
grep -q '^\[linuxai-local\]' "$PROFILE/pacman.conf"

echo "==> prompt library"
mkdir -p "$PROFILE/airootfs/home/linuxai/prompts"
cp -r "$SRC/library/prompts/." "$PROFILE/airootfs/home/linuxai/prompts/"
mkdir -p "$PROFILE/airootfs/usr/share/linuxai/image-backends"
cp -r "$SRC/library/image-backends/." "$PROFILE/airootfs/usr/share/linuxai/image-backends/"

echo "==> installing the LinuxAI AI layer (python) into /opt/linuxai"
rm -rf "$WORK/pysrc" && mkdir -p "$WORK/pysrc" && cp -r "$SRC/pyproject.toml" "$SRC/README.md" "$SRC/linuxai" "$WORK/pysrc/"
python -m pip install --quiet --no-compile --break-system-packages --cert /etc/ssl/certs/ca-certificates.crt \
    --target "$PROFILE/airootfs/opt/linuxai/lib" "$WORK/pysrc"

# The human's account: logs straight into LinuxAI on tty1.
echo 'linuxai:x:1000:1000:LinuxAI:/home/linuxai:/bin/bash' >> "$PROFILE/airootfs/etc/passwd"
echo 'linuxai::14871::::::'                                 >> "$PROFILE/airootfs/etc/shadow"
grep -q '^wheel:' "$PROFILE/airootfs/etc/group" 2>/dev/null || echo 'wheel:x:998:linuxai' >> "$PROFILE/airootfs/etc/group"
echo 'linuxai:x:1000:'                                      >> "$PROFILE/airootfs/etc/group"
[ -f "$PROFILE/airootfs/etc/gshadow" ] || echo 'root:!*::root' > "$PROFILE/airootfs/etc/gshadow"
echo 'linuxai:!*::'                                         >> "$PROFILE/airootfs/etc/gshadow"

# Identity and permissions.
sed -i -e "s/^iso_name=.*/iso_name=\"linuxai\"/" \
       -e "s/^iso_label=.*/iso_label=\"LINUXAI_$(date +%Y%m)\"/" \
       -e "s/^iso_publisher=.*/iso_publisher=\"LinuxAI\"/" \
       -e "s/^iso_application=.*/iso_application=\"LinuxAI live\"/" \
       -e "s/^iso_version=.*/iso_version=\"$VERSION\"/" "$PROFILE/profiledef.sh"
sed -i '/^file_permissions=(/a\  ["/etc/gshadow"]="0:0:400"\n  ["/etc/sudoers.d/10-linuxai"]="0:0:440"\n  ["/home/linuxai"]="1000:1000:750"\n  ["/home/linuxai/.bash_profile"]="1000:1000:644"\n  ["/usr/local/bin/linuxai-core"]="0:0:755"\n  ["/usr/local/bin/cortex"]="0:0:755"\n  ["/usr/local/bin/linuxai-session"]="0:0:755"\n  ["/usr/local/bin/linuxai-voice-setup"]="0:0:755"\n  ["/usr/local/bin/linuxai-screen"]="0:0:755"' "$PROFILE/profiledef.sh"

# Also show boot and login on the serial port (handy for VMs and automated tests). Give the live system room to
# write (archiso's default is 256 MB, which a browser profile and a Blender scene outgrow; it's RAM, used only as needed).
grep -rl 'archisobasedir' "$PROFILE/efiboot" "$PROFILE/syslinux" "$PROFILE/grub" 2>/dev/null \
    | xargs sed -i '/archisobasedir/ s/$/ console=tty0 console=ttyS0,115200 cow_spacesize=50%/'
# Rename the boot menu entries.
grep -rl 'Arch Linux install medium' "$PROFILE" 2>/dev/null | xargs -r sed -i 's/Arch Linux install medium/LinuxAI live/g'

echo "==> mkarchiso"
mkdir -p "$OUT"
mkarchiso -v -r -w "$WORK/mkarchiso" -o "$OUT" "$PROFILE"
ls -lh "$OUT"
