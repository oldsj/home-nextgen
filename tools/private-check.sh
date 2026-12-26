#!/usr/bin/env bash
# Refuses anything about a real house. This repo is public, and a push can't be taken back.
#
#   tools/private-check.sh push               git's pre-push hook, refs on stdin
#   tools/private-check.sh commits <range>    every commit in a range: added lines, file names, messages
#   tools/private-check.sh text [file]        a pull request title or description; stdin without a file
#
# The private words are one per line in ~/.config/home-nextgen/private-words.txt, or PRIVATE_WORDS_FILE.
# CI doesn't have them and sets NO_WORDS=1. Output names the place, never the text.
set -euo pipefail

words_file=${PRIVATE_WORDS_FILE:-$HOME/.config/home-nextgen/private-words.txt}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

if [ "${NO_WORDS:-}" = 1 ]; then
  : >"$tmp/words"
elif [ -r "$words_file" ]; then
  sed -E 's/(^|[[:space:]])#.*$//; s/^[[:space:]]+//; s/[[:space:]]+$//' "$words_file" | { grep -v '^$' || true; } >"$tmp/words"
  [ -s "$tmp/words" ] || { echo "Refused: the private word list is empty." >&2; exit 2; }
else
  echo "Refused: can't read the private word list. AGENTS.md says where it goes." >&2
  exit 2
fi

# Addresses on a home network, hardware addresses, home folders, HomeKit setup codes, and keys from
# `house new-key`.
# The made-up ones: 192.0.2.x, 02:00:00:..., /Users/you, and the setup codes on the last line.
shapes='(^|[^0-9.])(10\.[0-9]{1,3}|192\.168|172\.(1[6-9]|2[0-9]|3[01]))\.[0-9]{1,3}\.[0-9]{1,3}'
shapes+='|(^|[^0-9A-Fa-f:])([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}([^0-9A-Fa-f:]|$)'
shapes+='|/(Users|home)/[a-z]'
shapes+='|(^|[^0-9-])[0-9]{3}-[0-9]{2}-[0-9]{3}([^0-9-]|$)'
shapes+='|X-HM:[/]/'
shapes+='|house_[0-9a-f]{64}'
made_up='02:00:00(:[0-9A-Fa-f]{2}){3}|/(Users|home)/(you|runner)|(101-48-005|031-45-154|123-45-678|111-22-333)'

bad=0
# scan <where> <file of text>
scan() {
  local where=$1 file=$2 hits
  hits=$({ sed -E "s#$made_up#made-up#g" "$file" | grep -nE "$shapes" || true; } | cut -d: -f1 | tr '\n' ' ')
  if [ -n "$hits" ]; then echo "  $where: an address, folder, setup code or key (line $hits)" >&2; bad=1; fi
  if [ -s "$tmp/words" ]; then
    # `-` and `_` count as spaces, so a name is found in an ID or a file name too.
    hits=$({ tr '_-' '  ' <"$file" | grep -niwFf "$tmp/words" || true; } | cut -d: -f1 | tr '\n' ' ')
    hits+=$({ grep -niwFf "$tmp/words" "$file" || true; } | cut -d: -f1 | tr '\n' ' ')
    if [ -n "$hits" ]; then echo "  $where: a private word (line $hits)" >&2; bad=1; fi
  fi
}

commits() {
  local commit path
  git rev-list "$@" >"$tmp/commits"
  while read -r commit; do
    git log -1 --format=%B "$commit" >"$tmp/text"
    scan "${commit:0:9} message" "$tmp/text"
    if ! grep -qE '^[^ ]+@users\.noreply\.github\.com ([^ ]+@users\.noreply\.github\.com|noreply@github\.com)$' \
      <<<"$(git log -1 --format='%ae %ce' "$commit")"; then
      echo "  ${commit:0:9}: an email address that isn't GitHub's no-reply" >&2
      bad=1
    fi
    git diff-tree --root --no-commit-id -r -m --name-only --diff-filter=d -z "$commit" >"$tmp/paths"
    while IFS= read -r -d '' path; do
      printf '%s\n' "$path" >"$tmp/text"
      scan "${commit:0:9} a file name" "$tmp/text"
      # Lock files are long lists of public packages.
      case $path in *Cargo.lock | *package-lock.json) continue ;; esac
      git diff-tree --root --no-commit-id -r -m -p --text "$commit" -- ":(literal)$path" | sed -n 's/^+//p' >"$tmp/text"
      scan "${commit:0:9} $path" "$tmp/text"
    done <"$tmp/paths"
  done <"$tmp/commits"
}

case ${1:-} in
  push)
    while read -r _ local_sha _ remote_sha; do
      case $local_sha in *[!0]*) ;; *) continue ;; esac
      case $remote_sha in
        *[!0]*) commits "$local_sha" "^$remote_sha" --not --remotes ;;
        *) commits "$local_sha" --not --remotes ;;
      esac
    done
    ;;
  commits) shift; commits "$@" ;;
  text) cat -- "${2:-/dev/stdin}" >"$tmp/text"; scan "the text" "$tmp/text" ;;
  *) sed -n '2,10p' "$0" >&2; exit 2 ;;
esac

if [ $bad = 1 ]; then
  echo "Refused. A later commit doesn't remove it: rewrite the commit that holds it." >&2
  exit 1
fi
