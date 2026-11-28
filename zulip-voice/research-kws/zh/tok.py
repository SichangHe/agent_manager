import subprocess, sys
M="/tmp/zhkws/sherpa-onnx-kws-zipformer-wenetspeech-3.3M-2024-01-01"
def tokenize(words):
    open("/tmp/zhkws/work/_raw.txt","w").write("\n".join(words)+"\n")
    subprocess.run(["/tmp/zhkws/venv/bin/sherpa-onnx-cli","text2token","--tokens",f"{M}/tokens.txt","--tokens-type","ppinyin","/tmp/zhkws/work/_raw.txt","/tmp/zhkws/work/_tok.txt"],check=True)
    return [l.strip() for l in open("/tmp/zhkws/work/_tok.txt").read().strip().split("\n")]
if __name__=="__main__":
    sys.path.insert(0,"/tmp/zhkws/work"); from cands import ALL
    for w,t in zip(ALL,tokenize(ALL)): print(w,"->",t)
