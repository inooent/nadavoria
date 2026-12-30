"""Build the optional x64 Windows beat tracker and voice detector from an x64 Visual Studio developer shell."""
from hashlib import sha256
from pathlib import Path
from shutil import copyfile
from subprocess import run
from urllib.request import urlopen
from zipfile import ZipFile

ROOT = Path(__file__).resolve().parents[1]
CACHE = ROOT / "target/beat-this-build"
DEST = ROOT / "target/dist/release/beat-this"
ORT = "https://raw.githubusercontent.com/microsoft/onnxruntime/v1.24.4/include/onnxruntime/core/session/"
MODEL = "https://huggingface.co/nilsbc/beat-this-onnx/resolve/0d66b58/"
VOCALS = ("https://huggingface.co/csukuangfj/sherpa-onnx-spleeter-2stems-fp16/resolve/"
          "93ba771920ade509f8cbd6825b1a90856c797e08/vocals.fp16.onnx")
SPLEETER = "https://raw.githubusercontent.com/deezer/spleeter/6f2c8a2e283914faa544631430f65b793f1b1218/LICENSE"
WHEEL = ("https://files.pythonhosted.org/packages/8b/f4/6b89e297b93704345f0f3f8c62229bee323ef25682a3f9b4f89a39324950/"
         "onnxruntime-1.24.4-cp312-cp312-win_amd64.whl")


def fetch(name, url, digest):
    path = CACHE / name
    if path.exists() and sha256(path.read_bytes()).hexdigest() == digest:
        return path
    with urlopen(url, timeout=120) as stream:
        data = stream.read()
    if sha256(data).hexdigest() != digest:
        raise ValueError(f"Unexpected checksum for {name}")
    path.write_bytes(data)
    return path


def main():
    CACHE.mkdir(parents=True, exist_ok=True)
    headers = {
        "onnxruntime_c_api.h": "9ed0d7054a4e74249467365b25b415d36f51a44a6349e2a994a1812e4723d1e2",
        "onnxruntime_cxx_api.h": "5eb8809db561261210ffcafcf9823873f0603fd799542797b6b728bb3f75e5f6",
        "onnxruntime_cxx_inline.h": "022f4559009a35b157bc05a1aae9a59a2603a17e535d9410a49d0f9187f18039",
        "onnxruntime_ep_c_api.h": "e94ac3490697bdb107844fa9d403952ee7136134132a057eae5c1207b57ce352",
        "onnxruntime_float16.h": "88b242845d25981633a0bbd1c148e273cf8bfb016ea3f57c4af41a06530f72b0",
    }
    for name, digest in headers.items():
        fetch(name, ORT + name, digest)
    fetch("beat_this_small0.onnx", MODEL + "beat_this_small0.onnx",
          "53fda6e96afae7f44d898fa5f020272eda967a92839306bf7a3d0898fb8a0d9a")
    fetch("logmel.onnx", MODEL + "logmel.onnx", "f5afa499f5a42b05ea89a214561170cd4b76f92d67d3227f7c9833e8d79bbb43")
    fetch("Beat-This-LICENSE.txt", MODEL + "LICENSE", "909ab6549794a18e9bb243aacfadda4a5f308436fc2846f350755c53c4f06ae1")
    fetch("vocals.onnx", VOCALS, "24cef84aedcd1fe87c0b743ef3370ad34dc1fabf6c9014d6128a75a538c7b668")
    fetch("Spleeter-LICENSE.txt", SPLEETER, "b15e40c921ec6fe997e0d88ddab9c26fb915bebbbb9496530d3f98f317d4325a")
    # Only the CPU DLLs and notices are extracted. Python packages are not installed.
    with ZipFile(fetch("cpu.zip", WHEEL, "535b29475ca42b593c45fbb2152fbf1cdf3f287315bf650e6a724a0a1d065cdb")) as z:
        for item in ("LICENSE", "ThirdPartyNotices.txt", "capi/onnxruntime.dll", "capi/onnxruntime_providers_shared.dll"):
            (CACHE / Path(item).name).write_bytes(z.read("onnxruntime/" + item))
    run(["cl.exe", "/nologo", "/O2", "/MT", "/EHsc", "/std:c++17", "/I.",
         ROOT / "scripts/beat-this.cpp", "/Fe:beat-this.exe"], check=True, cwd=CACHE)
    run([CACHE / "beat-this.exe", "--prepare"], check=True, cwd=CACHE)
    DEST.mkdir(parents=True, exist_ok=True)
    for item in ("LICENSE", "ThirdPartyNotices.txt", "Beat-This-LICENSE.txt", "onnxruntime.dll",
                 "onnxruntime_providers_shared.dll", "logmel.ort", "beat_this_small0.ort", "vocals.ort", "Spleeter-LICENSE.txt",
                 "beat-this.exe"):
        copyfile(CACHE / item, DEST / item)


if __name__ == "__main__":
    main()
