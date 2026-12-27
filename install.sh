#!/bin/sh
# Compila PDF Reader e lo installa per l'utente corrente (niente sudo).
set -eu
cd "$(dirname "$0")"
PATH="$HOME/.cargo/bin:$PATH" cargo build --release
data="${XDG_DATA_HOME:-$HOME/.local/share}"
install -Dm755 target/release/pdfreader "$HOME/.local/bin/pdfreader"
install -Dm644 data/io.github.federaiko15.PDFReader.svg "$data/icons/hicolor/scalable/apps/io.github.federaiko15.PDFReader.svg"
mkdir -p "$data/applications"
sed "s|^Exec=pdfreader|Exec=$HOME/.local/bin/pdfreader|" data/io.github.federaiko15.PDFReader.desktop > "$data/applications/io.github.federaiko15.PDFReader.desktop"
# Senza questo una vecchia cache nasconderebbe la nuova icona.
touch "$data/icons/hicolor"
update-desktop-database "$data/applications"
echo "PDF Reader installato."
