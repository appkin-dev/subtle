#!/bin/sh
# Use Ubuntu's GTK bindings and either the packaged modules or a project venv.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
if [ -x "$root/.venv/bin/python" ]; then
    python="$root/.venv/bin/python"
else
    python=/usr/bin/python3
fi
export PYTHONPATH="$root"
exec "$python" -s -P -m subtle "$@"
