#!/usr/bin/env bash
# Apply the GitHub repository metadata declared in .github/repo-metadata.yml:
# the About panel (description + website) and the repository Topics.
#
#   scripts/set-repo-metadata.sh            # show current vs wanted, write nothing
#   GITHUB_TOKEN=... scripts/set-repo-metadata.sh --apply
#
# The token needs "Administration: write" (fine-grained) or `repo` (classic).
# GitHub's REST API has no endpoint for the social preview image: upload
# assets/preview.png under Settings -> Social preview (this script reminds you).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
META="$ROOT/.github/repo-metadata.yml"
APPLY=0

case "${1:-}" in
  "") ;;
  --apply) APPLY=1 ;;
  -h|--help)
    sed -n '2,10p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
    exit 0
    ;;
  *)
    echo "usage: $0 [--apply]" >&2
    exit 2
    ;;
esac

for tool in curl python3 sed; do
  command -v "$tool" >/dev/null || { echo "set-repo-metadata: $tool is required" >&2; exit 1; }
done

field() { # field <key> — scalar value with surrounding quotes stripped
  sed -n "s/^$1:[[:space:]]*//p" "$META" | head -n 1 | sed 's/^"\(.*\)"$/\1/'
}

REPO="$(field repo)"
DESCRIPTION="$(field description)"
HOMEPAGE="$(field homepage)"
SOCIAL="$(field social_preview)"
TOPIC_LIST=()
while IFS= read -r topic; do
  [ -n "$topic" ] && TOPIC_LIST+=("$topic")
done < <(sed -n '/^topics:/,/^[^ -]/p' "$META" | sed -n 's/^[[:space:]]*-[[:space:]]*//p')

[ -n "$REPO" ] && [ -n "$DESCRIPTION" ] || {
  echo "set-repo-metadata: $META has no repo/description" >&2
  exit 1
}
[ "${#TOPIC_LIST[@]}" -le 20 ] || {
  echo "set-repo-metadata: GitHub allows at most 20 topics (got ${#TOPIC_LIST[@]})" >&2
  exit 1
}

API="${GITHUB_API_URL:-https://api.github.com}"
TOKEN="${GITHUB_TOKEN:-${GH_TOKEN:-}}"
TMP="$(mktemp)"
trap 'rm -f "$TMP"' EXIT

# call <method> <path> [json-body] — writes the response to $TMP, prints the HTTP code
call() {
  local method="$1" path="$2" body="${3:-}"
  local args=(-sS -o "$TMP" -w '%{http_code}' -X "$method" -H 'Accept: application/vnd.github+json')
  [ -n "$TOKEN" ] && args+=(-H "Authorization: Bearer $TOKEN")
  [ -n "$body" ] && args+=(-H 'Content-Type: application/json' -d "$body")
  curl "${args[@]}" "$API$path"
}

json_get() { # json_get <python-expression over `d`>; JSON on stdin
  python3 -c 'import json,sys; d=json.load(sys.stdin); print(eval(sys.argv[1]))' "$1"
}

echo "repo:        $REPO"
echo "description: $DESCRIPTION"
echo "homepage:    $HOMEPAGE"
echo "topics:      ${TOPIC_LIST[*]}"
echo "social:      $SOCIAL"
echo

code="$(call GET "/repos/$REPO")"
if [ "$code" != "200" ]; then
  echo "GET /repos/$REPO -> HTTP $code: $(cat "$TMP")" >&2
  exit 1
fi
cur_desc="$(json_get 'd.get("description") or ""' < "$TMP")"
cur_home="$(json_get 'd.get("homepage") or ""' < "$TMP")"

code="$(call GET "/repos/$REPO/topics")"
cur_topics=""
if [ "$code" = "200" ]; then
  cur_topics="$(json_get '" ".join(sorted(d.get("names") or []))' < "$TMP")"
fi

echo "current:     description=${cur_desc:-<empty>}"
echo "             homepage=${cur_home:-<empty>}"
echo "             topics=${cur_topics:-<empty>}"
echo

if [ "$APPLY" -eq 0 ]; then
  echo "dry run — nothing written. Re-run with --apply (needs GITHUB_TOKEN) to update."
else
  [ -n "$TOKEN" ] || { echo "set-repo-metadata: --apply needs GITHUB_TOKEN (or GH_TOKEN)" >&2; exit 1; }

  payload="$(python3 -c 'import json,sys; print(json.dumps({"description": sys.argv[1], "homepage": sys.argv[2]}))' \
    "$DESCRIPTION" "$HOMEPAGE")"
  code="$(call PATCH "/repos/$REPO" "$payload")"
  if [ "$code" != "200" ]; then
    echo "PATCH /repos/$REPO -> HTTP $code: $(cat "$TMP")" >&2
    exit 1
  fi
  echo "updated description + homepage"

  names="$(python3 -c 'import json,sys; print(json.dumps({"names": sys.argv[1:]}))' "${TOPIC_LIST[@]}")"
  code="$(call PUT "/repos/$REPO/topics" "$names")"
  if [ "$code" != "200" ]; then
    echo "PUT /repos/$REPO/topics -> HTTP $code: $(cat "$TMP")" >&2
    exit 1
  fi
  echo "updated ${#TOPIC_LIST[@]} topics"
fi

echo
echo "Social preview (web UI only — the REST API has no endpoint for it):"
echo "  https://github.com/$REPO/settings  ->  Social preview  ->  Edit"
echo "  upload: $ROOT/$SOCIAL   (1280x640 PNG, under 1 MB)"