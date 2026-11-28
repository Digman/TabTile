"""以 Windows 产品的 Cargo 目标依赖生成许可清单。"""

import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from third_party_licenses import render


def main(work, arch):
    """用 work 中的 cargo tree 确定架构 arch 的分发范围，缺少许可时退出。"""
    names = {
        line.removesuffix(" (*)")
        for line in (work / "cargo-tree.txt").read_text(encoding="utf-8").splitlines()
        if line and " (" not in line.removesuffix(" (*)")
    }
    ids = {}
    for report in sorted(work.glob("*-licenses.json")):
        for entry in json.loads(report.read_text(encoding="utf-8"))["crates"]:
            package = entry["package"]
            name = f"{package['name']} v{package['version']}"
            if name in names and not package["id"].startswith("path+"):
                ids[name] = package["id"]

    if missing := names - ids.keys():
        raise SystemExit(f"Windows {arch} 的依赖缺少许可记录：{', '.join(sorted(missing))}")
    render(work, work / "THIRD-PARTY-LICENSES", set(ids.values()), f"Windows {arch}")
    (work / "license-packages.txt").write_text(
        "\n".join(sorted(ids.values())) + "\n", encoding="utf-8"
    )


if __name__ == "__main__":
    main(Path(sys.argv[1]), sys.argv[2])
