"""Prepare or check the two embedded PP-OCRv6 graphs for Windows ML and RTen (opset 9)."""
import argparse
import hashlib
from pathlib import Path

import numpy as np
import onnx
from onnx import TensorProto, helper, numpy_helper

ROOT = Path(__file__).resolve().parents[1] / "vendor" / "ocr"
UPSTREAM = {
    "det": "090f04abcd9d9a7498bc4ebf677e4cb9bdce1fe4197ddb7e529f1ef44e1ff94f",
    "rec": "6f327246b50388f3c176ae304bd95767ea6dc0c9ae92153ef8cbe210b3c14884",
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def check_native(model):
    require(model.ir_version == 4 and len(model.opset_import) == 1
            and model.opset_import[0].domain == "" and model.opset_import[0].version == 9,
            "Expected IR 4 and ONNX opset 9")
    onnx.checker.check_model(model, full_check=True)
    tensors = {t.name: t for t in model.graph.initializer}
    for node in model.graph.node:
        if node.op_type == "Upsample":
            scales = tensors[node.input[1]]
            require(len(scales.float_data) == 4, f"{node.name} needs explicit float scales")


def lower(model):
    # These rewrites rely on the exact constants in the pinned upstream graphs.
    # Reject a future change rather than silently altering sampling or rounding.
    tensors = {t.name: t for t in model.graph.initializer}
    values = {name: numpy_helper.to_array(t) for name, t in tensors.items()}
    for node in model.graph.node:
        if node.op_type in ("MaxPool", "AveragePool"):
            for attr in list(node.attribute):
                if attr.name == "ceil_mode":
                    require(helper.get_attribute_value(attr) == 0, node.name)
                    node.attribute.remove(attr)
        elif node.op_type == "Resize":
            attrs = {a.name: helper.get_attribute_value(a) for a in node.attribute}
            require(attrs == dict(mode=b"nearest", coordinate_transformation_mode=b"asymmetric",
                                  nearest_mode=b"floor"), node.name)
            x, roi, scales = node.input
            require(values[roi].size == 0 and
                    tuple(values[scales]) in [(1, 1, n, n) for n in (2, 4, 8)], node.name)
            # Older shape inference reads float_data only, ignoring raw_data.
            tensors[scales].CopyFrom(helper.make_tensor(
                scales, TensorProto.FLOAT, [4], values[scales].tolist()
            ))
            node.CopyFrom(helper.make_node("Upsample", [x, scales], node.output,
                                          name=node.name, mode="nearest"))
        elif node.op_type == "Slice":
            args = [values[i].tolist() for i in node.input[1:]]
            require(len(args) == 3 or (len(args) == 4 and args[3] == [1]), node.name)
            node.CopyFrom(helper.make_node("Slice", [node.input[0]], node.output,
                                          name=node.name, starts=args[0], ends=args[1], axes=args[2]))

    used = {name for node in model.graph.node for name in node.input}
    for t in list(model.graph.initializer):
        if t.name not in used:
            model.graph.initializer.remove(t)
    model.opset_import[0].version = 9
    model.ir_version = 4


def prepare(key, source):
    data = (source / f"PP-OCRv6_{key}_small.onnx").read_bytes()
    require(hashlib.sha256(data).hexdigest() == UPSTREAM[key], f"Unexpected {key} weights")
    model = onnx.load_from_string(data)
    if key == "rec":
        chars = next(p.value for p in model.metadata_props if p.key == "character")
        require(chars.encode() == (ROOT / "characters.txt").read_bytes(), "Character table mismatch")
    lower(model)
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
    # Keep the scale inputs last for reproducible serialized model hashes.
    scales = {node.input[1] for node in model.graph.node if node.op_type == "Upsample"}
    for t in list(model.graph.initializer):
        if t.name in scales:
            model.graph.initializer.remove(t)
            model.graph.initializer.append(t)
    model.doc_string = (
        "PP-OCRv6 small ONNX from RapidOCR. AutoKey adapted pooling, resizing and slicing "
        "to IR 4 / opset 9 and packed large weights as FP16 with FP32 casts for WinML. "
        "Copyright Baidu and/or the applicable PaddleOCR rights holders. Apache-2.0."
    )
    check_native(model)
    return model


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, help="RapidOCR 3.10.1 models directory")
    parser.add_argument("--out", type=Path, help="staging directory for rebuilt models")
    args = parser.parse_args()
    if bool(args.source) != bool(args.out):
        parser.error("Use both --source and --out, or neither to check the embedded graphs")
    for key in UPSTREAM:
        path = (args.out or ROOT) / f"{key}.onnx"
        if args.source:
            path.parent.mkdir(parents=True, exist_ok=True)
            onnx.save(prepare(key, args.source), path)
        model = onnx.load(path)
        check_native(model)
        print(path.name, hashlib.sha256(path.read_bytes()).hexdigest())
