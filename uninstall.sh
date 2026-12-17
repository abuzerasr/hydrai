#!/usr/bin/env sh
# Removes Hydrai from this folder: its containers and ALL its data (providers,
# keys, logs, subscription sign-ins) and its .env. Asks first.
#   ./uninstall.sh                 (HYDRAI_YES=yes ./uninstall.sh to skip the question)
# The code folder stays; delete it yourself afterwards if you like.
set -eu
exec sh "$(cd "$(dirname "$0")" && pwd)/install.sh" --remove
