#!/usr/bin/env bash
# Prueba el borde (`--borde`, ventana egui por X11) del AppImage en distros
# limpias con Xvfb y Mesa por software (sin GPU). Deja una captura por
# distro en $OUT. Con SIN_XKB=1 prueba sin libxkbcommon-x11: el borde debe
# salir con un mensaje claro, no con un pánico.
#
# Uso: tests/distros/borde.sh [distro…]   (ubuntu22 debian12 fedora arch opensuse)
set -uo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
ENGINE="${ENGINE:-$(command -v podman || command -v docker)}"
APP="${APP:-$ROOT/dist/Encaje-x86_64.AppImage}"
OUT="${OUT:-$ROOT/target/distro-tests/borde}"
DISTROS=("${@:-ubuntu22 debian12 fedora arch opensuse}")
# shellcheck disable=SC2206
DISTROS=(${DISTROS[*]})
mkdir -p "$OUT"
[[ -f "$APP" ]] || { echo "falta $APP: ejecuta packaging/build-dist.sh"; exit 1; }

spec() {
  case "$1" in
    ubuntu22) echo "encaje-runtime:__D__|apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends xvfb x11-apps imagemagick libgl1-mesa-dri libegl1 libgl1 libx11-xcb1 libxcursor1 libxi6 libxrandr2 libxkbcommon0 libxkbcommon-x11-0";;
    debian12) echo "encaje-runtime:__D__|apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends xvfb x11-apps imagemagick libgl1-mesa-dri libegl1 libgl1 libx11-xcb1 libxcursor1 libxi6 libxrandr2 libxkbcommon0 libxkbcommon-x11-0";;
    fedora)   echo "encaje-runtime:__D__|dnf install -y xorg-x11-server-Xvfb xwd ImageMagick mesa-dri-drivers mesa-libEGL mesa-libGL libXcursor libXi libXrandr libxkbcommon libxkbcommon-x11 procps-ng";;
    arch)     echo "encaje-runtime:__D__|pacman -Sy --noconfirm xorg-server-xvfb xorg-xwd imagemagick mesa libxcursor libxi libxrandr libxkbcommon libxkbcommon-x11 procps-ng";;
    opensuse) echo "encaje-runtime:__D__|zypper -n install xvfb-run xwd ImageMagick Mesa-dri Mesa-libEGL1 Mesa-libGL1 libXcursor1 libXi6 libXrandr2 libxkbcommon0 libxkbcommon-x11-0 procps";;
    *) return 1;;
  esac
}

declare -A RESULT
for d in "${DISTROS[@]}"; do
  s="$(spec "$d")"; s="${s//__D__/$d}" || { echo "distro desconocida: $d"; continue; }
  tag="encaje-borde2:$d"
  echo "━━ $d"
  if ! "$ENGINE" image exists "$tag" 2>/dev/null; then
    printf 'FROM %s\nRUN %s\n' "${s%%|*}" "${s#*|}" | "$ENGINE" build -q -t "$tag" -f - "$ROOT/tests/distros" >"$OUT/$d-imagen.log" 2>&1 \
      || { echo "  ✗ imagen (ver $OUT/$d-imagen.log)"; RESULT[$d]=imagen; continue; }
  fi
  w="$OUT/$d"; rm -rf "$w"; mkdir -p "$w"
  cp "$ROOT/tests/distros/borde-inside.sh" "$w/run.sh"; cp "$APP" "$w/Encaje.AppImage"
  pre=""; [[ "${SIN_XKB:-}" == 1 ]] && pre='rm -f /usr/lib*/libxkbcommon-x11.so* /usr/lib/x86_64-linux-gnu/libxkbcommon-x11.so*; '
  timeout 120 "$ENGINE" run --rm -v "$w":/out:Z "$tag" sh -c "$pre/out/run.sh /out/Encaje.AppImage --borde" >/dev/null 2>&1
  rm -f "$w/Encaje.AppImage"
  if [[ "${SIN_XKB:-}" == 1 ]]; then
    if grep -q "le falta libxkbcommon-x11" "$w/borde.log" && ! grep -q panicked "$w/borde.log"; then
      echo "  ✓ sin xkb: $(grep -o 'Instálala con: .*' "$w/borde.log" | head -1)"; RESULT[$d]=ok
    else
      echo "  ✗ sin xkb no dio el mensaje:"; tail -3 "$w/borde.log" | sed 's/^/    /'; RESULT[$d]=falla
    fi
    continue
  fi
  if grep -qi "panicked\|error:" "$w/borde.log" || ! grep -q "usr/bin/encaje --borde" "$w/rss.txt"; then
    echo "  ✗ el borde no quedó abierto:"; sed 's/^/    /' "$w/borde.log" | tail -5; RESULT[$d]=falla
  else
    rss=$(grep "usr/bin/encaje --borde" "$w/rss.txt" | awk '{print int($1/1024)}')
    echo "  ✓ abierto ($(head -1 "$w/borde.log")), RSS ${rss} MB, captura $w/pantalla.png"; RESULT[$d]=ok
  fi
done
echo "━━ resumen"; for d in "${DISTROS[@]}"; do printf '  %-10s %s\n' "$d" "${RESULT[$d]:-?}"; done
