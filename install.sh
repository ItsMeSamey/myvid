#!/bin/sh
set -eu
cd "$(dirname "$0")"
./build.sh
install -d "$HOME/.local/bin"
install -m 755 -s build/myvid "$HOME/.local/bin/myvid"
