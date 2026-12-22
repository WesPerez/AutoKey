# AutoKey 本地文字识别资源

文字监控使用随程序嵌入的 PP-OCRv6 small 模型、字符表和 OpenCC 简繁映射。两种推理引擎共用一份模型，不需要 Python、网络或外部模型文件。来源、版权和许可见 `MODEL_LICENSES.md`、`LICENSE`、`NOTICE` 和 `OpenCC-LICENSE.txt`。

## Windows 兼容性

按微软的 [Windows ML 版本表](https://learn.microsoft.com/en-us/windows/ai/windows-ml/onnx-versions)，Windows 10 1903 和 1909 的系统运行库仅支持到 opset 8。这些系统以及无法确认内部版本的系统直接使用内置的 [RTen 0.28.0](https://github.com/robertknight/rten/tree/96147920a58fd84057826dfd358a227c06d4447b)（Apache-2.0 或 MIT），不初始化 Windows ML。Windows 10 2004（内部版本 19041）及以上优先使用系统的 Windows ML。两者都在独立子进程中通过 CPU 执行，推理线程数按可用逻辑处理器数量的一半设置，最少 1 个，最多 4 个。两种引擎的浮点计算可能有微小差异。

Windows ML 子进程退出或推理报错时，本次监控改用 RTen，只对当前截图再识别一次。取消时不再发起重试。RTen 连续失败后，至少等待 1、2、4、8、16、30 秒再尝试，之后保持 30 秒，成功后复位。间隔内仍可匹配图片。诊断日志中的 `monitor_ocr_start` 记录引擎、系统内部版本和子进程 ID，`monitor_ocr_exit` 记录异常退出码及完成帧数，`monitor_ocr_fallback`、`monitor_ocr_retry` 和 `monitor_ocr_ready` 用于跟踪恢复。

## 模型格式

上游模型为 IR 10、opset 11。定位和识别模型的池化节点使用默认向下取整，去掉旧版无法解析的 `ceil_mode=0`。定位模型的六个整数倍最近邻缩放改用 `Upsample`，用 `float_data` 保存缩放系数以兼容旧版形状推断。识别模型的八个单位步长切片改用 `Slice` 属性。转换时检查采样方式、步长和常量，并清理不再引用的初始化数据。大权重继续用 FP16 存储，在计算前通过 `Cast` 转回 FP32。半精度舍入会造成与原始全精度权重的数值差异。

| 模型 | 上游 SHA-256 | 嵌入 SHA-256 |
| --- | --- | --- |
| `det.onnx` | `090f04abcd9d9a7498bc4ebf677e4cb9bdce1fe4197ddb7e529f1ef44e1ff94f` | `8382f37a3c9580ca2475aad6b0b77e2cd42223a7e0b9e90ef3d5915026ec7ddd` |
| `rec.onnx` | `6f327246b50388f3c176ae304bd95767ea6dc0c9ae92153ef8cbe210b3c14884` | `369a21a1b0d3fd9fe1f7677b493450804d35c0d67071c97aa52cd3c82cd12ae2` |

`characters.txt` 来自识别模型的 `character` 元数据，共 18708 个字符。`TSCharacters.txt` 来自 `opencc-python-reimplemented` 0.1.7，仅用于单字简繁归一化。

## 复现构建资源

开发时使用 Python、ONNX 1.24.0 和 NumPy。在仓库根目录运行 `python scripts/ocr_models.py` 可校验定位和识别模型的算子和形状。普通 Rust 构建不依赖 Python。

重新生成时，把 [RapidOCR 3.10.1](https://pypi.org/project/rapidocr/3.10.1/) wheel 中的 `rapidocr/models` 解压到临时目录。以下示例假定原始模型在 `target/rapidocr/models` 中。

```powershell
python scripts/ocr_models.py --source target/rapidocr/models --out target/ocr-staged
```

脚本核对上游哈希、字符表和转换条件，校验完成后输出两个嵌入模型的哈希。核对无误后再更新本目录。替换模型时，比较定位图和识别输出，覆盖不同分辨率、奇数宽度和最宽文字行。新增算子时需同步检查 `src/monitor/text/model.rs` 的 RTen 算子注册表。分别在正常环境和设置 `AUTOKEY_OCR_BACKEND=rten` 的测试进程中运行文字监控回归和独立 EXE 的子进程启动、识别与退出测试。
