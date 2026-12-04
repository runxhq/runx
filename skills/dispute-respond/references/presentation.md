---
schema: runx.registry-presentation.v1
title: Dispute response
summary: "Prepare and file a payment dispute response backed by receipt evidence, after approval."
---

# Dispute response

Read the selected Stripe merchant dispute and original charge; prepare source-bound, reason-specific evidence; submit a ready exact packet after one native approval; confirm the actual bank submission count and evidence by independent readback. `respond` prepares only, `from-evidence` reuses prior reads, and `file` continues a ready prepared response. `refund` owns a new refund; liability acceptance and closure are separate acts.
