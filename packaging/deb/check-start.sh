#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -lt 3 ]; then
  echo "Usage: $0 <package.deb> <window title> <command> [args...]" >&2
  exit 2
fi

deb="$1"
title="$2"
shift 2

name="start-check-$$"
context="$(mktemp -d)"

cleanup() {
  docker rm -f "$name-app" "$name-screen" >/dev/null 2>&1 || true
  docker volume rm "$name" >/dev/null 2>&1 || true
  docker image rm -f "$name-app" "$name-screen" >/dev/null 2>&1 || true
  rm -rf "$context"
}
trap cleanup EXIT

cp "$deb" "$context/app.deb"

docker build -q -t "$name-screen" - >/dev/null <<'DOCKERFILE'
FROM ubuntu:24.04
RUN apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq xvfb x11-utils
DOCKERFILE

docker build -q -t "$name-app" -f - "$context" >/dev/null <<'DOCKERFILE'
FROM ubuntu:24.04
COPY app.deb /app.deb
RUN apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends /app.deb dbus-daemon && useradd -m user
USER user
DOCKERFILE

docker volume create "$name" >/dev/null
docker run -d --name "$name-screen" --network none -v "$name:/tmp/.X11-unix" "$name-screen" \
  Xvfb :99 -ac -screen 0 1280x800x24 -nolisten tcp >/dev/null
docker run -d --name "$name-app" --network none -e DISPLAY=:99 -v "$name:/tmp/.X11-unix" "$name-app" \
  dbus-run-session -- "$@" >/dev/null

running() {
  [ "$(docker inspect -f '{{.State.Running}}' "$name-app")" = true ]
}

window_open() {
  docker exec "$name-screen" xwininfo -display :99 -root -tree 2>/dev/null | grep -F "\"$title\": (" >/dev/null
}

for _ in $(seq 60); do
  if window_open || ! running; then
    break
  fi
  sleep 0.5
done
sleep 5

if running && window_open; then
  echo "$title opened its window and kept running"
  exit 0
fi

echo "$title did not stay open:" >&2
docker logs "$name-app" >&2
exit 1
