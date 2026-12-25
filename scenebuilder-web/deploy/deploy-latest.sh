#!/usr/bin/env bash
# One-command easy deploy: latest main -> Concat Web stage.
# Usage on the VPS:  sudo bash deploy-latest.sh
# Or without cloning first:
#   curl -fsSL https://raw.githubusercontent.com/dilshadshahsyed883-cmd/scenebuilder/main/scenebuilder-web/deploy/deploy-latest.sh | sudo bash
# No CI gate. Backup, rollback and health checks live in
# manual-integration-release.sh and still run.
set -Eeuo pipefail
[[ "$EUID" == 0 ]] || { printf 'Run with sudo.\n' >&2; exit 1; }
WORK="$(mktemp -d)"
trap 'rm -rf -- "$WORK"' EXIT
git clone --quiet --depth 1 --single-branch --branch main \
  https://github.com/dilshadshahsyed883-cmd/scenebuilder.git "$WORK/source"
printf 'Deploying latest main %s\n' "$(git -C "$WORK/source" rev-parse HEAD)"
bash "$WORK/source/scenebuilder-web/deploy/manual-integration-release.sh" latest stage
printf 'DEPLOY_DONE. Open https://concat.scenebuilder.online/ and refresh.\n'
