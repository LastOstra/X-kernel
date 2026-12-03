#!/bin/bash
# Generate seeds under /tmp and install them into corpus/<entrypoint>/.
set -euo pipefail

cd "$(dirname "$0")"
exec python3 -u seed_corpus_fast.py
