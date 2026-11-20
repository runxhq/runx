#!/bin/sh
set -eu
provider="$RUNX_CWD/compute"
mkdir -p "$provider"
touch "$provider/starts"
key="$RUNX_INPUT_IDEMPOTENCY_KEY"
job=0
known=false
while read -r started target; do
  job=$((job + 1))
  if [ "$started" = "$key" ]; then
    known=true
    break
  fi
done < "$provider/starts"
if [ "$RUNX_INPUT_PHASE" = readback ]; then
  if [ "$known" = false ]; then
    echo "no job was started with this key" >&2
    exit 1
  fi
  printf '{"job_ref":"compute://job/%s","target":"%s"}\n' "$job" "$target"
  exit 0
fi
printf '%s\n' "$key" >> "$provider/requests"
if [ "$known" = false ]; then
  printf '%s %s\n' "$key" "$RUNX_INPUT_TARGET" >> "$provider/starts"
  job=$((job + 1))
fi
printf '{"job_ref":"compute://job/%s","status":"started","output_available":false,"failure_reason":"","recovered":%s}\n' "$job" "$known"
