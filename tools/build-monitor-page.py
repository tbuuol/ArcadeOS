#!/usr/bin/env python3
"""Baut aus Syfy-UI die ArcadeOS-Monitoring-Seite.

    tools/build-monitor-page.py <Syfy-UI-Ordner> br-external/board/arcadeos/overlay/usr/share/arcadeos/monitor

Syfy-UI (https://github.com/tbuuol/Syfy-UI) ist seit 2026-12-12 selbst die Monitor-Seite (Englisch, Layout 1920,
3D-Stadt); es liest status.json wie auf dem Geraet. Nur die Repo-Fassung hat den Demo-Teil (demoTick), der eine feste
status.json mit "demo": true weiterlaufen laesst: der wird hier entfernt. Dazu kommen lib/ (three.js-Bundle + Lizenz)
und fonts/ (Schriften + OFL-Texte): die Seite laedt nichts von aussen.
Ergebnis = die Seite, die auf dem Geraet laeuft (/state/web/monitor), Byte fuer Byte.
"""
import os
import shutil
import sys

src, dst = sys.argv[1], sys.argv[2]
s = open(os.path.join(src, "index.html"), encoding="utf-8").read()


def cut(a, b):
    """Text von a bis vor b entfernen; beide muessen genau einmal vorkommen"""
    global s
    for m in (a, b):
        if s.count(m) != 1:
            sys.exit(f"Syfy-UI passt nicht mehr (Marke {s.count(m)}x statt 1x): {m[:70]!r}")
    i = s.index(a)
    s = s[:i] + s[s.index(b, i):]


def rep(old, new):
    global s
    if s.count(old) != 1:
        sys.exit(f"Syfy-UI passt nicht mehr ({s.count(old)}x statt 1x): {old[:70]!r}")
    s = s.replace(old, new)


cut("// Demo (Syfy-UI repo):", "async function poll() {\n")
rep("""    let raw = await r.json();
    if (raw.demo) { if (!demoBase) { demoBase = raw; raw.t0 = raw.t; } raw = JSON.parse(JSON.stringify(demoTick(demoBase))); }
    const d = normalize(raw);
""", "    const d = normalize(await r.json());\n")
for left in ("demoTick", "demoBase"):
    if left in s:
        sys.exit(f"Demo-Rest gefunden: {left}")

for ext in ("googleapis", "gstatic", "https://"):
    if ext in s:
        sys.exit(f"Seite laedt etwas von aussen ({ext}): alles muss lokal liegen")
open(os.path.join(dst, "index.html"), "w", encoding="utf-8").write(s)
# Ordner lib/ und fonts/ genau wie in Syfy-UI (alte Dateien darin weg)
for d in ("lib", "fonts"):
    shutil.rmtree(os.path.join(dst, d), ignore_errors=True)
    shutil.copytree(os.path.join(src, d), os.path.join(dst, d))
print("ok", len(s.encode()))
