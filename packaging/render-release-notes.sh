#!/bin/sh
set -eu

die() {
    printf 'render-release-notes: %s\n' "$*" >&2
    exit 1
}

[ "$#" -eq 1 ] || die 'usage: render-release-notes.sh vX.Y.Z'

tag=$1
case "$tag" in
    v[0-9]*.[0-9]*.[0-9]*) ;;
    *) die 'tag must use the vX.Y.Z format' ;;
esac
printf '%s\n' "${tag#v}" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' ||
    die 'tag must use the vX.Y.Z format'

version=${tag#v}
repo=https://github.com/ar4y-dru/Ar4yCommand
downloads="$repo/releases/download/$tag"
icons="https://raw.githubusercontent.com/ar4y-dru/Ar4yCommand/main/docs/icons"

asset() {
    name=$1
    label=$2
    printf '[%s](%s/%s)' "$label" "$downloads" "$name"
}

icon() {
    slug=$1
    name=$2
    printf '<img src="%s/%s.svg" width="20" height="20" alt="%s" title="%s">' \
        "$icons" "$slug" "$name" "$name"
}

printf '# ar4yCommander %s\n\n' "$tag"

tag_notes=$(git tag -l --format='%(contents)' "$tag" 2>/dev/null || :)
if [ -n "$tag_notes" ]; then
    printf '%s\n\n' "$tag_notes"
fi

cat <<EOF
## Выберите пакет · Choose your package

Значок показывает дистрибутив, для которого предназначен пакет. Для большинства
пользователей достаточно выбрать свою систему и архитектуру; установочный скрипт
из [README]($repo#установка-на-linux) делает тот же выбор автоматически.

The icon identifies the target distribution. Choose your distribution and
architecture below, or let \`install.sh\` select the matching package automatically.

| Пакет / Package | Дистрибутивы / Distributions | Архитектура / Architecture | Скачать / Download |
| --- | --- | --- | --- |
| $(icon ubuntu Ubuntu) $(icon linuxmint 'Linux Mint') $(icon debian Debian) $(icon popos 'Pop!_OS') $(icon zorin 'Zorin OS') **DEB · Ubuntu 24.04 / Debian 13** | Ubuntu 24.04, Linux Mint 22.x, Debian 13, LMDE 7, Pop!_OS 24.04, Zorin OS 18.x | x86-64, ARM64 | $(asset "ar4ycommander_${version}_amd64.deb" x86-64) · $(asset "ar4ycommander_${version}_arm64.deb" ARM64) |
| $(icon debian Debian) $(icon ubuntu Ubuntu) $(icon linuxmint 'Linux Mint') **DEB · Debian 12 ABI** | Debian 12, Ubuntu 22.04, Linux Mint 21.x, LMDE 6 | x86-64, ARM64 | $(asset "ar4ycommander_${version}_debian12_amd64.deb" x86-64) · $(asset "ar4ycommander_${version}_debian12_arm64.deb" ARM64) |
| $(icon fedora Fedora) **RPM · Fedora 44** | Fedora 44 | x86-64, ARM64 | $(asset "ar4ycommander-${version}-1.fc44.x86_64.rpm" x86-64) · $(asset "ar4ycommander-${version}-1.fc44.aarch64.rpm" ARM64) |
| $(icon opensuse openSUSE) **RPM · openSUSE Leap 16** | openSUSE Leap 16.0 | x86-64 | $(asset "ar4ycommander-${version}-1.opensuse.leap.x86_64.rpm" x86-64) |
| $(icon opensuse openSUSE) **RPM · openSUSE Tumbleweed** | openSUSE Tumbleweed | x86-64 | $(asset "ar4ycommander-${version}-1.opensuse.tumbleweed.x86_64.rpm" x86-64) |
| $(icon archlinux Arch) $(icon manjaro Manjaro) $(icon endeavouros EndeavourOS) $(icon cachyos CachyOS) **Pacman** | Arch Linux и производные | x86-64 | $(asset "ar4ycommander-${version}-1-x86_64.pkg.tar.zst" x86-64) |
| $(icon flatpak Flatpak) $(icon linux Linux) **Flatpak bundle** | Дистрибутивы с Flatpak | x86-64, ARM64 | $(asset "com.ar4y.Ar4yCommander-x86_64.flatpak" x86-64) · $(asset "com.ar4y.Ar4yCommander-aarch64.flatpak" ARM64) |
| $(icon appimage AppImage) $(icon linux Linux) **AppImage** | Дистрибутивы с FUSE или \`--appimage-extract-and-run\` | x86-64, ARM64 | $(asset "ar4ycommander-${version}-x86_64.AppImage" x86-64) · $(asset "ar4ycommander-${version}-aarch64.AppImage" ARM64) |
| $(icon linux Linux) **Linux binary** | Независимый исполняемый файл и архив | x86-64, ARM64 | $(asset "ar4ycommander-linux-x86_64" x86-64) · $(asset "ar4ycommander-linux-x86_64.tar.gz" архив) · $(asset "ar4ycommander-linux-aarch64" ARM64) · $(asset "ar4ycommander-linux-aarch64.tar.gz" архив) |
| $(icon debian Debian) $(icon linux Linux) **Portable binary · Debian 12 ABI** | Системы с библиотеками Debian 12 | x86-64, ARM64 | $(asset "ar4ycommander-debian12-x86_64.tar.gz" x86-64) · $(asset "ar4ycommander-debian12-aarch64.tar.gz" ARM64) |
| $(icon linux Linux) **Source archive** | Сборка из исходников | Любая | $(asset "ar4ycommander-${version}-source.tar.gz" tar.gz) |

### Проверка загрузки · Verify downloads

Скачайте $(asset SHA256SUMS SHA256SUMS), затем проверьте файл:

\`\`\`sh
sha256sum -c SHA256SUMS
\`\`\`

Подробные инструкции и сведения о provenance находятся в
[docs/quality.md]($repo/blob/$tag/docs/quality.md).
EOF
