#!/usr/bin/env python3
"""PaddleOCR runner for rustdesk-skill.

Usage: python ocr.py <image_path> [lang=ch]
Output: JSON array of {text, confidence, x1, y1, x2, y2}
"""
from contextlib import redirect_stdout
import json
import os
import sys


def box(polygon, text, confidence):
    xs, ys = zip(*polygon)
    return {
        "text": text,
        "confidence": round(float(confidence), 4),
        "x1": int(min(xs)),
        "y1": int(min(ys)),
        "x2": int(max(xs)),
        "y2": int(max(ys)),
    }


def recognize(image_path, lang):
    os.environ.setdefault("PADDLE_PDX_DISABLE_MODEL_SOURCE_CHECK", "True")
    try:
        import paddleocr
    except ImportError as exc:
        raise SystemExit(
            f"PaddleOCR is unavailable. Install the dependencies from ocr/requirements.txt. ({exc})"
        ) from exc

    version = tuple(map(int, getattr(paddleocr, "__version__", "2.0.0").split(".")[:2]))
    modern_api = version >= (3, 0)
    use_v6 = version >= (3, 7) and lang in {"japan", "en", "ch", "chinese_cht"}
    try:
        if modern_api:
            # Windows Paddle's oneDNN executor can fail on the CPU model.
            options = {"enable_mkldnn": False} if sys.platform == "win32" else {}
            if use_v6:
                options.update(
                    text_detection_model_name="PP-OCRv6_medium_det",
                    text_recognition_model_name="PP-OCRv6_medium_rec",
                )
            else:
                options["lang"] = lang
            ocr = paddleocr.PaddleOCR(
                use_doc_orientation_classify=False,
                use_doc_unwarping=False,
                use_textline_orientation=True,
                **options,
            )
        else:
            ocr = paddleocr.PaddleOCR(lang=lang, use_angle_cls=True, show_log=False)
    except Exception as exc:
        model = "PP-OCRv6 Medium" if use_v6 else f"the PaddleOCR model for {lang}"
        fallback = (
            " To select a different language model, set RDS_OCR_LANG=en or RDS_OCR_LANG=zh."
            if lang == "japan" and not use_v6
            else ""
        )
        raise SystemExit(
            f"Could not load {model}. "
            f"First use needs network access to download the model. ({exc}){fallback}"
        ) from exc

    if modern_api:
        return [
            box(polygon, text, confidence)
            for page in ocr.predict(image_path)
            for polygon, text, confidence in zip(
                page["rec_polys"], page["rec_texts"], page["rec_scores"]
            )
        ]
    return [
        box(polygon, text, confidence)
        for page in ocr.ocr(image_path, cls=True) or []
        for polygon, (text, confidence) in page or []
    ]


def main():
    boxes = []
    if len(sys.argv) >= 2:
        lang = sys.argv[2] if len(sys.argv) > 2 else "ch"
        with redirect_stdout(sys.stderr):
            boxes = recognize(sys.argv[1], lang)

    # Write UTF-8 bytes directly to avoid Windows CP1252 console encoding issues
    out = json.dumps(boxes, ensure_ascii=False)
    sys.stdout.buffer.write(out.encode("utf-8"))
    sys.stdout.buffer.write(b"\n")
    sys.stdout.buffer.flush()


if __name__ == "__main__":
    main()
