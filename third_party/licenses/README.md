# OCR third-party notices

## PP-OCRv6 MNN weights

- Source registry: RapidOCR v3.10.0, `rapidocr/default_models.yaml`.
- Artifacts: PP-OCRv6 small detection and recognition MNN files.
- License: Apache-2.0, as explicitly declared for all model artifacts registered in the pinned RapidOCR model-license notice.
- Attribution: upstream model weights are attributed to Baidu and/or the applicable PaddleOCR rights holders; RapidOCR's engineering/conversion work remains separately attributed to RapidOCR Authors.
- Pinned hashes and download locations: `docs/PP_OCRV6_SMALL_MANIFEST.json`.

## PP-OCRv6 character dictionary

- Source: PaddleOCR commit `b03f46425e8ff4442b268ce449e3eef758146cd4`, file `ppocr/utils/dict/ppocrv6_dict.txt`.
- License: Apache-2.0 under the PaddleOCR repository license.
- Exact source file size: 74,947 bytes.
- Git blob: `270082aa29aec1ff3ac74d0d575c90399216f74d`.
- SHA-256: `b5f2bfe2bdd9448429e3e82b51c789775d9b42f2403d082b00662eb77e401c5d`.

The RapidOCR model notice explicitly excludes dictionary URLs from its model-artifact license declaration; this project therefore pins the dictionary independently to PaddleOCR's own repository and license. No separately contributed corpus or sample-image dataset is bundled.
