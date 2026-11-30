---
name: watermark-check-workflow
description: Admit a known binary control, call the watermark skill and route on its coverage.
---
This test workflow restores published-encoder control bytes, admits them, and passes the resulting descriptor to the real detector. The matched branch runs on an SDXL detection. A second conditional checks that the unchecked production SynthID finding and original digest survive composition.

The FLUX PNG and JPEG came from the upstream `save_image` and `WatermarkEmbedder` functions in [Black Forest Labs revision 802fb47](https://github.com/black-forest-labs/flux/blob/802fb4713906133fcbd0d8dc5351620ca4773036/src/flux/util.py). The input is a synthetic 256 × 256 float32 RGB tensor. Red and green are 128. Blue is 174 when `(floor(x/16) + floor(y/16)) % 4 == 0` and 82 otherwise. Transform bytes by `value / 127.5 - 1` before calling the encoder. Both signs of float chroma occur. The upstream float decoder scores the saved PNG 46/46. The byte-domain decoder scores it 18/46.

The 273 × 256 neutral-gray JPEG uses three separate component scans at horizontal sampling factors 3, 2 and 1, with a restart interval of 32. Libjpeg-turbo encoded its raw YCbCr planes and independently decoded every sample as 128.
