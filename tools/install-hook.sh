#!/bin/sh
# Installs the pre-push hook for this clone and all of its worktrees.
set -eu
hook=$(git rev-parse --path-format=absolute --git-common-dir)/hooks/pre-push
if [ -e "$hook" ] && ! grep -q private-check "$hook"; then
  echo "There is already another pre-push hook. Move it away first." >&2
  exit 1
fi
mkdir -p "$(dirname "$hook")"
cat >"$hook" <<'HOOK'
#!/bin/sh
check=$(git rev-parse --show-toplevel)/tools/private-check.sh
[ -x "$check" ] || { echo "Push refused: this branch has no tools/private-check.sh." >&2; exit 1; }
exec "$check" push
HOOK
chmod +x "$hook"
echo "Installed the pre-push hook."
