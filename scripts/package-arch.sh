#!/usr/bin/env bash
# Build an Arch package from the current working tree (including uncommitted
# changes; ignored files such as target/ are excluded).
#
#   scripts/package-arch.sh             build dist/niriplay-<ver>-<rel>-x86_64.pkg.tar.zst
#   scripts/package-arch.sh --install   build, then install it with sudo pacman -U
#   scripts/package-arch.sh --clean     remove build/ and dist/
set -euo pipefail

cd -- "$(dirname -- "$0")/.."
root=$PWD
pkgname=niriplay
build_dir=$root/build/arch
dist_dir=$root/dist

install_after=0
case "${1:-}" in
    "") ;;
    --install) install_after=1 ;;
    --clean) rm -rf -- "$build_dir" "$dist_dir"; echo "Removed build/ and dist/."; exit 0 ;;
    *) echo "usage: $0 [--install|--clean]" >&2; exit 2 ;;
esac

[[ -f /etc/arch-release ]] || { echo "This script targets Arch Linux." >&2; exit 1; }
for cmd in makepkg pacman cargo rustc pkg-config git tar sed; do
    command -v "$cmd" >/dev/null || { echo "Missing required command: $cmd" >&2; exit 1; }
done

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
[[ -n $version ]] || { echo "Could not read version from Cargo.toml." >&2; exit 1; }
src_name="$pkgname-$version"

if [[ -n $(git status --porcelain) ]]; then
    echo "Note: packaging uncommitted changes in the working tree."
fi

rm -rf -- "$build_dir"
mkdir -p -- "$build_dir" "$dist_dir"

# Source tarball: tracked and untracked (non-ignored) files that still exist.
git ls-files -z --cached --others --exclude-standard | while IFS= read -r -d '' file; do
    [[ -e $file ]] && printf '%s\0' "$file"
done | tar --create --gzip --null --files-from - \
    --transform "s,^,$src_name/," \
    --file "$build_dir/$src_name.tar.gz"

# makepkg must see PKGBUILD next to the source tarball; set pkgver from Cargo.toml.
sed "s/^pkgver=.*/pkgver=$version/" packaging/arch/PKGBUILD > "$build_dir/PKGBUILD"

cd -- "$build_dir"
export PKGDEST=$dist_dir BUILDDIR=$build_dir/work SRCDEST=$build_dir
makepkg --force --syncdeps --noconfirm --cleanbuild
pkgfile=$(makepkg --packagelist)

echo
echo "Built: $pkgfile"

if (( install_after )); then
    sudo pacman -U "$pkgfile"
    echo "Installed. Run: niriplay --help"
else
    echo "Install with: sudo pacman -U \"$pkgfile\""
fi
