#!/bin/bash
# Development setup. Sets the git hooks path of this clone to .githooks: after that, each commit
# builds and installs the new binary (scripts/install.sh, log in target/install.log).
# Undo: git config --unset core.hooksPath
set -euo pipefail
cd "$(dirname "$0")/.."
git config core.hooksPath .githooks
echo "git hooks path: .githooks (post-commit runs scripts/install.sh)"
./scripts/install.sh
