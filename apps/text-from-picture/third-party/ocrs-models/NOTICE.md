# ocrs text-detection and text-recognition models

These two files are the pre-trained neural networks this app reads pictures
with. They are not SeedDesk's work and are not under SeedDesk's license.

| File | sha256 |
| --- | --- |
| `text-detection.rten` | `f15cfb56bd02c4bf478a20343986504a1f01e1665c2b3a0ad66340f054b1b5ca` |
| `text-recognition.rten` | `e484866d4cce403175bd8d00b128feb08ab42e208de30e42cd9889d8f1735a6e` |

- Upstream project: [ocrs-models](https://github.com/robertknight/ocrs-models)
  by Robert Knight, the model half of the [ocrs](https://github.com/robertknight/ocrs)
  OCR engine this app links.
- Published weights: <https://huggingface.co/robertknight/ocrs>, declared
  there as **CC BY-SA 4.0**. `LICENSE.txt` beside this file is that license.
- Retrieved from the project's own distribution point, which its
  `ocrs/examples/download-models.sh` names:
  - `https://ocrs-models.s3-accelerate.amazonaws.com/text-detection.rten`
  - `https://ocrs-models.s3-accelerate.amazonaws.com/text-recognition.rten`
- Training data: HierText (CC BY-SA 4.0), per the upstream README. The models
  detect and recognize text locally; the app needs no runtime network access.

The model files are committed, so builds do not fetch them. Their exact bytes
are embedded with `include_bytes!`; model loading needs no runtime path or
filesystem access.

Standard app build, production-check and test goals check the model files with
`scripts/third_party_notices.py`, which records their SHA-256 digests in the
generated notices.
