# AutoKey 本地文字识别资源

文字监控使用随程序嵌入的 PP-OCRv6 small 模型、字符表和 OpenCC 简繁映射。运行时调用 Windows ML，不需要 Python、网络或外部模型文件。来源、版权和许可见 `MODEL_LICENSES.md`、`LICENSE`、`NOTICE` 和 `OpenCC-LICENSE.txt`。

模型经过 IR 版本兼容处理，并将大权重以 FP16 存储后在模型输入处转回 FP32。原模型的 opset 保持 11，IR 从 10 改为 8，增加 Cast 节点。半精度舍入会造成数值差异。原始模型 SHA-256 分别为 `090f04abcd9d9a7498bc4ebf677e4cb9bdce1fe4197ddb7e529f1ef44e1ff94f` 和 `6f327246b50388f3c176ae304bd95767ea6dc0c9ae92153ef8cbe210b3c14884`。当前嵌入的 det.onnx 和 rec.onnx 的 SHA-256 分别为 9d51afe8e7c065c1f9b35e1f37a34044b6b3653e9f77cb1374d09cf97299e62f 和 54ce14d30d593c752cd9b956690e9f343d5f88c07383db787d05c98ec4161d1d。

`characters.txt` 来自识别模型的 `character` 元数据，共 18708 个字符。`TSCharacters.txt` 来自 `opencc-python-reimplemented` 0.1.7，仅用于单字简繁归一化。

## 复现构建资源

取 [RapidOCR 3.10.1](https://pypi.org/project/rapidocr/3.10.1/) wheel 的 rapidocr/models 目录，在临时目录中核对上面的原始文件哈希。以下代码使用 ONNX 1.24.0 与 NumPy。先运行模型校验并核对生成文件哈希，再更新本目录。修改模型后重新执行文字识别回归和独立 EXE 生命周期测试。

```python
from pathlib import Path
import numpy as np
import onnx
from onnx import TensorProto, helper, numpy_helper

for key in ("det", "rec"):
    model = onnx.load(f"PP-OCRv6_{key}_small.onnx")
    assert model.ir_version == 10 and model.opset_import[0].version == 11
    model.ir_version = 8
    if key == "rec":
        chars = next(p.value for p in model.metadata_props if p.key == "character")
        Path("characters.txt").write_bytes(chars.encode())
    for tensor in model.graph.initializer:
        if tensor.data_type != TensorProto.FLOAT or len(tensor.raw_data) < 1024:
            continue
        weights = numpy_helper.to_array(tensor)
        if np.max(np.abs(weights)) > 65504:
            continue
        name = tensor.name
        tensor.CopyFrom(numpy_helper.from_array(weights.astype(np.float16), name + "_packed"))
        model.graph.node.insert(0, helper.make_node(
            "Cast", [tensor.name], [name], to=TensorProto.FLOAT, name=name + "_to_fp32"
        ))
    model.doc_string = (
        "PP-OCRv6 small ONNX from RapidOCR. AutoKey converted the IR header to version 8 "
        "and packs large FP32 weights as FP16 with FP32 casts for WinML. Copyright Baidu "
        "and/or the applicable PaddleOCR rights holders. Apache-2.0."
    )
    onnx.checker.check_model(model)
    Path(f"{key}.onnx").write_bytes(model.SerializeToString())
```
