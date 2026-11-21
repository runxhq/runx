#!/bin/sh
set -eu
book="$RUNX_CWD/provider"
mkdir -p "$book"
touch "$book/requests" "$book/held"
operation="$1"
key="$RUNX_INPUT_IDEMPOTENCY_KEY"
to="${RUNX_INPUT_TO:-}"
printf '%s\t%s\t%s\t%s\t%s\n' "$operation" "$RUNX_INPUT_PHASE" "$key" "$to" "${RUNX_INPUT_BODY:-}" >> "$book/requests"
held() {
  while read -r held_key held_to; do
    if [ "$held_key" = "$key" ]; then
      printf '{"entry_ref":"ledger://%s","to":"%s"}\n' "$key" "$held_to"
      return 0
    fi
  done < "$book/held"
  return 1
}
case "$RUNX_INPUT_PHASE" in
  lookup) held || echo null ;;
  readback) held || { echo "the ledger keeps no entry under this key" >&2; exit 1; } ;;
  perform)
    if [ -f "$book/refuse" ] && grep -qx "$to" "$book/refuse"; then
      printf '{"refused":"the ledger refuses entries for %s"}\n' "$to"
      exit 0
    fi
    # entry.send's provider keeps a write sent again under its key as the one
    # it holds; entry.post's declares nothing of the kind, so keeps each.
    case "$operation" in
      entry.send) held > /dev/null || printf '%s %s\n' "$key" "$to" >> "$book/held" ;;
      *) printf '%s %s\n' "$key" "$to" >> "$book/held" ;;
    esac
    held ;;
esac
