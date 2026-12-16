# OCR 引擎评估与集成决策

**评估日期：2026-12-15**

## 结论

当前实现采用 `ocr-rs 2.4.1`（Rust crate）+ MNN CPU 后端 + PP-OCRv6 small 模型，已接入后台识别、模型安装、结果编辑与导出。它提供离线检测与识别、置信度和边界框，并覆盖简体中文、繁体中文、英文、日文及多种拉丁文字。自动化构建/测试不等于真实设备识别验收；准确率、延迟和峰值内存仍需使用本项目样本测量。

**首批默认模型倾向 PP-OCRv6 small，而不是 tiny 或 medium：**
- tiny 不支持日文，不符合多语言桌面工具的基础目标。
- small 覆盖简繁中文、英文、日文和 46 种拉丁文字，定位为平衡型。
- medium 属于精度优先档，模型与内存成本应在有实际样本和设备基准后再决定是否作为可选高精度模型。
- 韩文、阿拉伯文、泰文等非拉丁文字暂不承诺由 v6 small 覆盖；后续按语言模型族单独评估 PP-OCRv5 对应模型。

## 候选比较

| 候选 | 优点 | 主要限制 | 结论 |
|---|---|---|---|
| `ocr-rs 2.4.1` + MNN | 原生 Rust API；PP-OCRv4/v5/v6；离线检测与识别；支持边界框、置信度；可选 Metal/OpenCL/Vulkan 等后端 | 需要分发 MNN 原生运行库；跨平台构建和线程安全仍须实测 | **已接入** |
| RapidOCR / ONNX Runtime | ONNX 模型生态较成熟；模型覆盖语言广；后端选择灵活 | 当前仓库没有直接、窄接口的 Rust 集成；需额外维护推理绑定和模型预处理适配 | 保留为备选 |
| `ocrs` + RTen | Rust 原生推理栈、集成路径较轻 | 默认模型定位不满足项目首批 CJK 需求，中文模型生态需额外适配 | 不作为首发引擎 |

## 关键事实与风险

1. `ocr-rs` crate 的文档列出 PP-OCRv6 tiny/small/medium，并说明 small/medium 支持 50 种语言，其中包括简体中文、繁体中文、英文、日文和 46 种拉丁文字；tiny 不支持日文。
2. `ocr-rs` 提供 `OcrEngine::new(...)` 和 `recognize(...)` 高层接口，识别结果含文本、置信度与边界框；混合横排/竖排文本有按调用启用的旋转识别模式。
3. `ocr-rs` 的文档说明 CPU 预编译 MNN 库在兼容平台可自动使用；Windows GNU 目标有额外 MinGW 运行库注意事项。本项目当前 CI 使用 Windows MSVC，因此必须以本仓库真实 Windows CI 构建为准，不能把 docs.rs Linux 构建视为 Windows 兼容证明。
4. `ocr-rs` 与 PaddleOCR 项目采用 Apache-2.0。模型文件必须逐个固定来源和版本，并核对对应模型卡/发布包许可证；不得仅凭模型家族名称推断每个下载文件许可。
5. Windows CI 已确认上游 MNN 预编译 ZIP 可用 `tar.exe` 解压；CI 对归档文件固定 SHA-256（`24166165…1ab91a`）校验。静态包的 `/MT` 与项目 `/MD` CRT 不兼容；当前改用 MNN 动态库路径并将 DLL 纳入 CI 产物验证。2026-12-15 的 Windows CI 已通过 workspace check、tests、Clippy、Release 构建、DLL 暂存和 Artifact 上传。真实机器运行时识别、最终体积、macOS/Linux ABI 兼容性仍待验证。
6. 当前没有经过本项目真实截图语料评估的准确率、延迟或内存数据。上游 benchmark 不等于本项目设备上的体验承诺。

## 集成约束

- **离线优先**：识别图像和文本不上传；翻译网络能力独立、显式启用。
- **按需模型**：安装包不默认塞入所有语言模型。首用时提示模型大小与来源，允许用户取消；模型缓存目录可查看和清理。
- **完整性校验**：模型清单固定模型版本、文件名、来源 URL 和 SHA-256；可信字节数可选，缺省时仍强制 SHA-256 与 1 GiB 单文件硬上限。下载写入临时文件，校验通过后原子替换；失败/取消清理临时文件，不能留下半成品。
- **来源 URL 与重定向**：清单只接受绝对 HTTPS URL，不接受 URL 内嵌账号密码或 fragment；共享 DownloadManager 在每次重定向后检查 scheme，拒绝 HTTPS 降级到 HTTP，并支持受限流式下载。
- **任务隔离**：模型初始化和推理均运行在 CoreRuntime 工作线程；GPUI 只消费状态、进度和结果。取消至少要能阻止排队任务开始，并在引擎允许的边界停止后续阶段。
- **单引擎并发策略**：先按一个模型实例串行推理，避免多任务重复加载模型和不可控内存峰值；确认 MNN/OcrEngine 的线程安全保证后再扩大并发。
- **结果模型**：保留原图尺寸下的边界框坐标、识别文本、置信度和稳定顺序；结果点击可定位回原图；复制文本不丢失换行。
- **不伪装完成**：缺少模型、模型校验失败、后端不可用和识别失败必须分别显示；无模型时不返回空成功结果。

## PP-OCRv6 small 资产来源核验（2026-12-15）

已从 RapidOCR v3.10.0 官方模型注册表核对到以下 MNN 权重来源：

| 运行时文件名 | 固定来源 URL | SHA-256 |
|---|---|---|
| `PP-OCRv6_small_det.mnn` | `https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/mnn/PP-OCRv6/det/PP-OCRv6_det_small.mnn` | `a41bcf051c24b67c46172005915f8b8f6a0272cb30b11bf9f16cca4231d21ee1` |
| `PP-OCRv6_small_rec.mnn` | `https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/mnn/PP-OCRv6/rec/PP-OCRv6_rec_small.mnn` | `3ed704bdc5495002225237444384437617777bd962fa048d5d09d1444b98564b` |

已进一步核对 RapidOCR 的授权声明历史：v3.10.0 标签内的旧版 `MODEL_LICENSES.md` 只覆盖当时第 6 节列出的制品，不能单独作为 MNN 文件的授权依据；但 RapidOCR 后续在提交 `1b9573d0ed566141a4158226094b3be934bd4a9c`（2026-11-11，`docs: update model license`）更新了官方 `MODEL_LICENSES.md`，明确声明 `default_models.yaml` 中登记的全部模型、全部版本和推理格式（包括 MNN）均为 Apache-2.0。v3.10.0 的 `default_models.yaml` 确实登记了本项目使用的 PP-OCRv6 small MNN 检测/识别文件及对应 SHA-256，因此按该后续官方授权声明，这两个模型权重属于其覆盖范围。该声明明确排除 `dict_url` 字典资源；字典仍需独立核实授权与来源，不能套用模型权重的许可结论。

**字典资产来源与许可已核实：**

- RapidOCR v3.10.0 注册表给出的 small 字典地址是 `paddle/PP-OCRv6/rec/PP-OCRv6_rec_small/ppocrv6_dict.txt`，但该注册表没有为该字典提供 SHA-256；RapidOCR 的模型许可声明也明确不把字典纳入模型权重的 Apache-2.0 声明范围。
- 已定位到 `ocr-rs` 锁定版本对应的运行时字典文件 `models/ppocr_keys_v6_small.txt`，固定在 commit `664a945953e46186b37203fa4902a20d60a32809`。Git tree 记录其大小为 74,947 字节；对该固定版本文件内容重新计算得到 SHA-256 `b5f2bfe2bdd9448429e3e82b51c789775d9b42f2403d082b00662eb77e401c5d`。该哈希与此前 Rust 消费者实现记录一致。
- `ocr-rs` 的转换脚本说明此运行时文件由 Paddle 模型目录的 `inference.yml` 中 `PostProcess.character_dict` 按字符逐行导出；因此它是 `ocr-rs` 明确使用的运行时文件，而不是仅凭相似文件名猜测与 RapidOCR 字典等价。
- 已进一步从 PaddleOCR 仓库定位到 `ppocr/utils/dict/ppocrv6_dict.txt`。该文件与上述 `ocr-rs` 固定版本字典具有相同 Git blob SHA `270082aa29aec1ff3ac74d0d575c90399216f74d`，文件大小同为 74,947 字节，证明两处文件内容逐字节一致。PaddleOCR 仓库根目录提供 Apache-2.0 LICENSE，字典目录 README 说明此目录包含字典与语料，但也提示部分贡献语料需自行尊重版权；字典文件本身没有独立许可证头或逐文件授权声明。
- 字典与 PaddleOCR 仓库中的 `ppocr/utils/dict/ppocrv6_dict.txt` 逐字节一致，文件大小 74,947 字节，SHA-256 为 `b5f2bfe2bdd9448429e3e82b51c789775d9b42f2403d082b00662eb77e401c5d`。它位于 PaddleOCR 根目录 Apache-2.0 许可覆盖的仓库中；字典目录 README 将字典文件与另行贡献的语料区分。项目已固定 PaddleOCR commit `b03f46425e8ff4442b268ce449e3eef758146cd4`，并随项目保留上游 LICENSE。
- 检测和识别权重的 SHA-256 来自 RapidOCR v3.10.0 固定注册表。注册表没有可信字节数，因此清单省略这两个文件的 `size_bytes`，由强制 SHA-256 校验和下载硬上限保障，不编造大小。可直接导入的清单位于 `docs/PP_OCRV6_SMALL_MANIFEST.json`。

核对依据：
- [RapidOCR v3.10.0 模型注册表](https://github.com/RapidAI/RapidOCR/blob/main/python/rapidocr/default_models.yaml)
- [RapidOCR 模型许可声明](https://github.com/RapidAI/RapidOCR/blob/main/python/MODEL_LICENSES.md)
- [ocr-rs PP-OCRv6 small 文件名与使用方式](https://github.com/zibo-chen/ocr-rs/blob/664a945953e46186b37203fa4902a20d60a32809/docs/README.zh.md)
- [ocr-rs 字符集转换脚本](https://github.com/zibo-chen/ocr-rs/blob/664a945953e46186b37203fa4902a20d60a32809/script/convert_paddle_to_mnn.py)

## 实施顺序

1. **进行中**：已在 workspace 加入固定版本 `ocr-rs = 2.4.1`；Windows MSVC CI 已通过 MNN 动态库链接、workspace 测试、Clippy、Release 构建、DLL 暂存和 Artifact 上传。上游静态 MNN 包与项目 CRT 不匹配，因此不使用忽略链接器检查的方式规避。
2. **核心适配已提交**：`newtools-ocr` 提供 PP-OCRv6 small 文件路径与存在性检查、结果领域类型、边界框裁剪和 CoreRuntime 后台识别任务。GPUI 已接入最近截图识别和从磁盘导入 PNG/JPEG 图片识别、后台进度与取消、结果文本/置信度/源图像像素边界框列表、复制与导出；支持对已有文本框重识别，也支持在原图预览中任意拖拽框选并把新识别结果追加到当前列表。结果支持单条编辑/删除、批量选择/复制/删除和上移/下移排序。
3. **模型安装核心已提交**：版本化清单、HTTPS 来源校验、大小限制、SHA-256 流式校验、暂存目录、原子目录安装、取消清理和已安装模型复核均有实现与测试；OCR 安装流程现已通过共享下载管理器排队、下载、显示总体进度，并在安装后清理临时下载记录和文件。共享下载引擎也已增加 HTTPS 重定向降级保护及对应测试。
4. **模型交付已完成**：PP-OCRv6 small 三份资源均有固定 URL、SHA-256 和许可来源；清单可直接导入，权重大小缺省时按 SHA-256 与硬上限校验。
5. **评估工具已实现，真实语料验收待执行**：`newtools-ocr::evaluate_dataset` 支持版本化 JSON 清单、相对/绝对本地图片路径、单次模型加载和串行推理，报告逐样本文本/区域数/置信度/耗时及汇总 CER、空白分词 WER、Exact match；清单与编辑距离均有资源上限。样例见 [OCR_EVALUATION_DATASET.example.json](OCR_EVALUATION_DATASET.example.json)，使用方式见 [OCR 工作流](OCR_WORKFLOW.md)。尚未提供自有中英日语料，因此不能据此声称识别准确率、延迟或峰值内存已经达标；峰值内存仍需平台工具单独采样。
6. **GPUI OCR 首版已接入**：最近截图识别、模型清单导入与安装、模型下载进度/取消、结果列表、逐条/全部/所选复制、TXT/JSON 导出、已有文本框重识别、任意拖拽选区识别并追加、结果批量删除和顺序调整。
7. 再验证 macOS、Linux X11/Wayland；硬件加速后端作为可选优化，不作为 CPU 基础功能的前提。

## 参考资料

- [ocr-rs 2.4.1 crate 文档](https://docs.rs/crate/ocr-rs/2.4.1)
- [ocr-rs 高层 API 文档](https://docs.rs/ocr-rs/2.4.1/ocr_rs/)
- [ocr-rs 上游仓库](https://github.com/zibo-chen/ocr-rs)
- [PaddleOCR 官方仓库与许可证](https://github.com/PaddlePaddle/PaddleOCR)
- [PaddleOCR OCR 模型文档](https://www.paddleocr.ai/latest/en/version3.x/pipeline_usage/OCR.html)
- [RapidOCR 模型清单](https://rapidai.github.io/RapidOCRDocs/main/en/model_list/)
- [ocrs crate 文档](https://docs.rs/ocrs/latest/ocrs/)



## HTTPS model installation transport

The OCR model layer now provides `download_and_install_model_bundle`, which downloads the three artifacts from a caller-supplied manifest over HTTPS, rejects redirects that leave HTTPS, enforces bounded request timeouts, checks Content-Length when supplied, and then uses the existing streaming size/SHA-256 verification and transactional installation. The repository now includes a reviewed, immutable PP-OCRv6 small manifest at `docs/PP_OCRV6_SMALL_MANIFEST.json`; the same file is parsed and validated by a unit test.


## PP-OCRv6 small charset candidate pin (2026-12-15)

The runtime charset consumed by the pinned `ocr-rs 2.4.1` API has now been located in the exact upstream repository revision used for the integration:

- Source: [`ocr-rs/models/ppocr_keys_v6_small.txt`](https://github.com/zibo-chen/ocr-rs/blob/664a945953e46186b37203fa4902a20d60a32809/models/ppocr_keys_v6_small.txt)
- Immutable source revision: `664a945953e46186b37203fa4902a20d60a32809`
- Git tree byte size: `74947`
- Recomputed SHA-256: `b5f2bfe2bdd9448429e3e82b51c789775d9b42f2403d082b00662eb77e401c5d`
- Git blob identity: `270082aa29aec1ff3ac74d0d575c90399216f74d`

The SHA-256 was calculated from the decoded UTF-8 file content returned for that immutable revision. The file is the exact runtime dictionary expected by `OcrModelFiles::pp_ocr_v6_small`. The pinned PaddleOCR source file has the same Git blob and size, and the PaddleOCR repository root applies Apache-2.0 to the repository contents. Its dictionary README separately warns about contributed corpus material; no contributed corpus or dataset is redistributed here. The dictionary is therefore included in the hash-pinned manifest with its upstream LICENSE preserved.

The model weights are covered by RapidOCR's later official model notice; the dictionary is not covered by that notice and is instead sourced directly from PaddleOCR under the PaddleOCR repository license.


The PP-OCRv6 small manifest validator now also enforces the exact three runtime filenames expected by `OcrModelFiles::pp_ocr_v6_small`. This prevents a syntactically valid but mismatched manifest from installing files that the OCR runtime will never find. Unit fixtures use the production filenames and cover rejection of alternate detection, recognition, and charset names.


## Shared download manager integration (2026-12-15)

The GPUI OCR model installer now uses `DownloadManager` for each manifest artifact rather than opening a second, private HTTP download path. Downloads run in the shared task runtime, report aggregate bundle progress, honor task cancellation, and remove temporary queue records/files after verified installation or failure. The download manager now blocks redirects from an HTTPS origin to HTTP while continuing to support normal HTTP-origin downloads and HTTPS upgrades. A unit test covers HTTPS-to-HTTPS, HTTPS-to-HTTP, HTTP-to-HTTPS, and redirect-limit behavior.

The installer verifies each downloaded stream against the manifest SHA-256 and, when supplied, exact byte size before atomic installation. When the upstream registry does not publish a trustworthy byte length, the shared DownloadManager enforces a 1 GiB hard ceiling during streaming.


### License scope correction (2026-12-15)

The v3.10.0 tag contains an older `MODEL_LICENSES.md` revision whose Section 6 list does not enumerate the v3.10.0 MNN files. However, RapidOCR subsequently published an updated official notice at commit `1b9573d0ed566141a4158226094b3be934bd4a9c` (2026-11-11, `docs: update model license`). That notice explicitly covers every model in `rapidocr/default_models.yaml`, across all versions and inference formats, including MNN. The v3.10.0 registry contains the PP-OCRv6 small MNN detector and recognizer with the exact SHA-256 values recorded above, so the later official notice covers these two model artifacts under Apache-2.0. The notice explicitly excludes `dict_url` resources; the charset is independently sourced from PaddleOCR's Apache-2.0 repository and its license text is retained separately.


License evidence links:
- [RapidOCR model license notice, immutable commit 1b9573d0](https://github.com/RapidAI/RapidOCR/blob/1b9573d0ed566141a4158226094b3be934bd4a9c/python/MODEL_LICENSES.md)
- [RapidOCR v3.10.0 model registry](https://github.com/RapidAI/RapidOCR/blob/v3.10.0/python/rapidocr/default_models.yaml)


## Model manifest byte-length policy

A manifest may omit `size_bytes` when the upstream release registry publishes a SHA-256 digest but no trustworthy byte length. SHA-256 remains mandatory for every artifact. Each artifact is still subject to a hard 1 GiB transfer and installation ceiling; when a byte length is supplied, both exact length and SHA-256 must match. The shared DownloadManager enforces the ceiling while streaming, before writing an over-limit chunk.

The PP-OCRv6 small MNN weight digests are pinned to RapidOCR v3.10.0's official registry. The small character dictionary is pinned separately to PaddleOCR commit `b03f46425e8ff4442b268ce449e3eef758146cd4`, where the exact file is 74,947 bytes with Git blob `270082aa29aec1ff3ac74d0d575c90399216f74d`. It is part of PaddleOCR's Apache-2.0-licensed repository; its dictionary README distinguishes dictionary files from separately contributed corpus data. The PaddleOCR license text is included in `third_party/licenses/PaddleOCR-LICENSE.txt`.


The checked-in importable manifest is `docs/PP_OCRV6_SMALL_MANIFEST.json`. A unit test parses and validates this exact file, including the pinned detection/recognition digests and dictionary byte length. Third-party notices and the applicable Apache-2.0 license texts are collected under `third_party/licenses/`.


## Importing an image for text extraction

The OCR page accepts an image captured by the application or selected from disk. The file picker currently advertises PNG and JPEG; the extension check is case-insensitive and the file must exist as a non-empty regular file. Image decoding and inference remain in the OCR worker, not the GPUI render path. Selecting a new source image clears the previous result document and any active region-selection state before recognition starts.
