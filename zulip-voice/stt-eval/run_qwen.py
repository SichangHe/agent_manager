"""Qwen3-ASR-1.7B (the model of works-stt, here the reference PyTorch weights on a GPU: a stand-in for the Mac's Core ML and MLX conversions) over every manifest item, greedy, no context.
Three decodes per item, so that any language policy can be scored afterwards without decoding again: `auto` (the model names the language itself, as works-stt does by default),
`en` and `zh` (language forced). `p_en`, `p_zh`: the model's probability of English and Chinese where it names the language.
Appends to `data/hyp.jsonl` ({id, auto_lang, auto, en, zh, p_en, p_zh}); items already there are skipped.
usage: python -I run_qwen.py [--batch 16] [--device cuda:0]   (python of a venv with qwen-asr and torch)"""
import argparse, json, sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).parent))
import librosa, torch
from huggingface_hub import snapshot_download
from qwen_asr import Qwen3ASRModel
from lib import DATA, load

p = argparse.ArgumentParser(); p.add_argument("--batch", type=int, default=16); p.add_argument("--device", default="cuda:0")
args = p.parse_args()
REVISION = "7278e1e70fe206f11671096ffdd38061171dd6e5"
done = {r["id"] for r in load("hyp.jsonl")}
items = sorted((r for f in ("public.jsonl", "real.jsonl", "tts.jsonl", "derived.jsonl") for r in load(f) if r["id"] not in done), key=lambda r: r["s"])
asr = Qwen3ASRModel.from_pretrained(snapshot_download("Qwen/Qwen3-ASR-1.7B", revision=REVISION), dtype=torch.bfloat16, device_map=args.device)
tok = asr.processor.tokenizer
a, b = (tok.encode(f"language {x}<asr_text>", add_special_tokens=False) for x in ("English", "Chinese"))
k = next(i for i in range(len(a)) if a[i] != b[i])
EN, ZH = a[k], b[k]


def decode(wavs: list, language: str | None) -> tuple[list[str], torch.Tensor]:
    prompt = asr._build_text_prompt(context="", force_language=language)
    inputs = asr.processor(text=[prompt] * len(wavs), audio=wavs, return_tensors="pt", padding=True).to(asr.model.device).to(asr.model.dtype)
    out = asr.model.generate(**inputs, max_new_tokens=300, do_sample=False, output_scores=True)
    texts = tok.batch_decode(out.sequences[:, inputs["input_ids"].shape[1]:], skip_special_tokens=True, clean_up_tokenization_spaces=False)
    return texts, (torch.softmax(out.scores[k].float(), -1) if len(out.scores) > k else torch.zeros(len(wavs), len(tok)))


with (DATA / "hyp.jsonl").open("a") as f:
    for i in range(0, len(items), args.batch):
        rows = items[i : i + args.batch]
        wavs = [librosa.load(DATA / r["wav"], sr=16000, mono=True)[0] for r in rows]
        auto, probs = decode(wavs, None)
        en, _ = decode(wavs, "English")
        zh, _ = decode(wavs, "Chinese")
        for j, r in enumerate(rows):
            head, tag, text = auto[j].partition("<asr_text>")
            lang = head.removeprefix("language").strip() if tag else ""
            f.write(json.dumps({"id": r["id"], "auto_lang": lang, "auto": (text if tag else head).strip(), "en": en[j].strip(), "zh": zh[j].strip(), "p_en": round(probs[j, EN].item(), 4), "p_zh": round(probs[j, ZH].item(), 4)}, ensure_ascii=False) + "\n")
        f.flush()
        print(f"{i + len(rows)}/{len(items)}", file=sys.stderr)
