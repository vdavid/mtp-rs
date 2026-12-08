#!/usr/bin/env bash
# Keep the agent docs lean: AGENTS.md loads in every agent session and subagent, and a
# CLAUDE.md loads whenever an agent works in its directory. Depth goes in DETAILS.md
# (AGENTS.md § Docs). Lower a cap when the docs shrink; raising one needs a reason.
# Run by `just docs-budget` (part of `just check`) and by CI.
set -euo pipefail
cd "$(dirname "$0")/.."

AGENTS_CAP=1200
CLAUDE_CAP=600

echo "[*] Checking agent doc sizes..."
fail=0
words=$(wc -w < AGENTS.md | tr -d ' ')
if [ "$words" -gt "$AGENTS_CAP" ]; then
    echo "[!] AGENTS.md has $words words (cap $AGENTS_CAP). Move depth to a DETAILS.md or docs/ and add a router line."
    fail=1
fi
while IFS= read -r f; do
    w=$(wc -w < "$f" | tr -d ' ')
    if [ "$w" -gt "$CLAUDE_CAP" ]; then
        echo "[!] $f has $w words (cap $CLAUDE_CAP, aim 300–400). Move depth to its DETAILS.md."
        fail=1
    fi
done < <(find crates -name CLAUDE.md -not -path '*/target/*')
if [ "$fail" -eq 0 ]; then
    echo "[+] Agent docs within budget"
fi
exit "$fail"
