---
name: watermark-check
description: Check original image bytes or generated token IDs for named public AI watermarks. Return each signal's evidence and coverage to the calling workflow.
---

# Watermark check

Use this skill when a review workflow needs a finding it can attribute to a particular file and watermark scheme. Give it an original PNG or JPEG. When an upstream workflow already admitted the file, pass the complete artifact descriptor to `scan-artifact`. Both entry points read the same immutable bytes through runx. The decoder runs inside the JavaScript worker. It needs no host executable, package installation, network, model weights or credentials.

## Use it in a workflow

A workflow with a file path calls `scan`. A workflow with the output of `artifact.admit` in the same logical run calls the following step. The descriptor is scoped to that run. A later workflow calls `scan` on its own copy of the original image bytes.

```yaml
- id: watermarks
  skill: ../watermark-check#scan-artifact
  inputs: {artifact: $steps.original.artifact}
```

Read `$steps.watermarks.report.checks.sdxl.status` for the SDXL decision and `$steps.watermarks.report.checks.synthid.status` for production SynthID coverage. A completed run can contain zero completed measurements. A read or authorization failure stops the workflow. The skill makes no global AI-authorship decision.

## Image checks

The image packet `runx/watermark-check.report.v1` carries the native SHA-256 digest, detected file format and four named findings. A measured image signal carries the number of matching bits, the payload length and its detection threshold. Each check is scoped to the public encoder version and payload.

- **SDXL.** At least 36 of 48 bits yields `detected`. A score of 28 through 35 gives `inconclusive`. At most 27 gives `not_detected`. Anyone can apply this pattern to an existing image. [Stability AI reference](https://github.com/Stability-AI/generative-models/blob/main/scripts/demo/detect.py)
- **FLUX.** Check for the exact payload from Black Forest Labs' original FLUX implementation. Its encoder operates on float32 color values before byte quantization. Score the magnitude of the largest signed Haar coefficient in each block. The integer-to-bit conversion drops two leading zeros, leaving 46 bits on the wire. [FLUX encoder](https://github.com/black-forest-labs/flux/blob/main/src/flux/util.py)
- **Stable Diffusion v1.** Check the complete 136-bit ASCII payload from the CompVis reference script. FLUX and SD v1 use an exact-match threshold here. A lower count is retained for inspection and does not meet that rule. [CompVis encoder](https://github.com/CompVis/stable-diffusion/blob/main/scripts/txt2img.py)
- **Production SynthID.** The local package has no production media decoder or provider connection. Its finding is `not_checked` with a reason. A provider check, if desired, is a separate operation with its own destination and authority. [Google SynthID](https://deepmind.google/models/synthid/)

The local image envelope is single-frame PNG or single-picture JPEG, up to 4 MiB compressed and 4,194,304 pixels, with both dimensions at least 256. An unsupported format, incomplete image or size limit leaves the pixel signals unchecked. Other image, audio, video and text schemes fall outside these image measurements. The detector uses stored pixel order. JPEG decoder rounding, recompression and resizing can change a score near a decision threshold.

## SynthID Text with the published reference profile

Call `synthid-text` with 1–1,024 generated token IDs and the original tokenizer's EOS IDs. Remove prompt tokens first. This method checks DeepMind's public single-key reference configuration (key 654, tournament depth 30, four preceding tokens, history 1,024). It accepts no secret key. It cannot attribute arbitrary pasted prose to Gemini. Use the original generation IDs to avoid tokenizer drift. [Pinned reference implementation](https://github.com/google-deepmind/synthid-text/tree/6452fbb837d0ad4281ccddb94b0af75d219b1a14)

The text packet `runx/watermark-check.text_finding.v1` contains scored positions, total bit trials, observed ones and the base-10 logarithm of the one-sided binomial p-value. It omits repeated contexts and stops at the first EOS. A p-value below 0.001 yields `detected` for the public profile. With no eligible positions the result is `inconclusive`. The threshold is a per-test statistical rule. Production accuracy across languages, editing patterns and multiple tested documents needs a representative calibration set.

## Reproduction

From the OSS repository, run `runx test skills/watermark-check`. With a file in your current workspace use `runx skill ./skills/watermark-check -i path=images/original.png --json`. Package tests use Node to restore the exact binary controls from their checked-in base64 representation. All three skill methods execute in runx itself. The third-party decoder sources and notices are recorded in [the codec notices](references/codec-notices.md).
