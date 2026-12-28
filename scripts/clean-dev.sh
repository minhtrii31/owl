#!/bin/bash
# Preview generated Owl build files. --all includes dist/build.noindex/Owl.app.
# --yes removes only verified outputs. Sources, history, target/tmp and
# files outside this project are always kept.
set -eu
cd -P "$(dirname "$0")"
exec /usr/bin/python3 -I -B ./clean_dev.py "$@"
