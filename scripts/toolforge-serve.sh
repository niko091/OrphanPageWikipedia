#!/bin/sh
set -eu

tool_data=${TOOL_DATA_DIR:?}
if [ -r "$tool_data/launch-dashboard.sh" ]; then
    exec /bin/bash "$tool_data/launch-dashboard.sh"
fi

export ORPHANWIKI_LIFT_WING=live
exec target/release/orphanwiki serve --bind 0.0.0.0 --port "${PORT:-8000}" \
    --collection-database "$tool_data/collection.sqlite"
