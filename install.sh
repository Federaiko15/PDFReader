#!/bin/sh
# Compila Foglio e lo installa per l'utente corrente (niente sudo).
set -eu
cd "$(dirname "$0")"
PATH="$HOME/.cargo/bin:$PATH" cargo build --release
data="${XDG_DATA_HOME:-$HOME/.local/share}"
install -Dm755 target/release/foglio "$HOME/.local/bin/foglio"
install -Dm644 data/dev.foglio.Foglio.svg "$data/icons/hicolor/scalable/apps/dev.foglio.Foglio.svg"
mkdir -p "$data/applications"
sed "s|^Exec=foglio|Exec=$HOME/.local/bin/foglio|" data/dev.foglio.Foglio.desktop > "$data/applications/dev.foglio.Foglio.desktop"
update-desktop-database "$data/applications"
echo "Foglio installato."
