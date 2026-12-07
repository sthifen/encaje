#!/bin/sh
Xvfb :9 -screen 0 1920x1080x24 >/dev/null 2>&1 & XP=$!
sleep 1
export DISPLAY=:9 XDG_RUNTIME_DIR=/tmp/rt HOME=/tmp/h ENCAJE_NOTCH_FIJO=1 ENCAJE_PRUEBA_FONDO=1 APPIMAGE_EXTRACT_AND_RUN=1
mkdir -p /tmp/rt /tmp/h; chmod 700 /tmp/rt
echo "xkb-x11: $(ls /usr/lib*/libxkbcommon-x11.so.0 /usr/lib/x86_64-linux-gnu/libxkbcommon-x11.so.0 2>/dev/null | head -1 || true)" > /out/borde.log
"$@" >> /out/borde.log 2>&1 & BP=$!
sleep 10
xwd -root -silent | convert xwd:- -crop 600x400+660+0 /out/pantalla.png
ps -eo rss,args | grep "[-]-borde" > /out/rss.txt
kill $BP $XP 2>/dev/null; sleep 1
