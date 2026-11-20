#!/bin/sh
set -eu
provider="$RUNX_CWD/compute"
printf '%s\n' "$RUNX_INPUT_JOB_REF" >> "$provider/inspections"
checks=0
while read -r line; do
  checks=$((checks + 1))
done < "$provider/inspections"
status=completed
available=true
if [ "$checks" -lt 2 ]; then
  status=running
  available=false
fi
printf '{"job_ref":"%s","status":"%s","output_available":%s,"failure_reason":""}\n' "$RUNX_INPUT_JOB_REF" "$status" "$available"
