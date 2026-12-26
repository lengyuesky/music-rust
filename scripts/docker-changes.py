"""只有能确定与宿主镜像无关的推送才跳过构建。使用 Ubuntu runner 自带的 Python 3.11+。"""

import subprocess
import sys
import tomllib
from pathlib import Path


IGNORED = (
    "README.md",
    ".gitignore",
    "docs/**",
    "plugins/**",
    "tests/fixtures/**",
    "crates/lxsc-jsrt/**",
    "crates/lxsc-plugin-sdk/**",
    ".github/workflows/ci.yml",
    ".github/workflows/release.yml",
    "scripts/generate-plugin-index.mjs",
    "scripts/package-plugin",
    "scripts/plugin-tools*.mjs",
    "scripts/release*.mjs",
)


def git(*args):
    return subprocess.check_output(["git", *args], text=True)


def normalized_lock(ref, plugins):
    lock = tomllib.loads(git("show", f"{ref}:Cargo.lock"))
    for package in lock["package"]:
        # 只剔除本地插件自身的版本，保留依赖列表与所有外部包的完整信息。
        if "source" not in package and package["name"] in plugins:
            del package["version"]
    return lock


def needs_image(before):
    if before == "0" * 40:
        return True

    # 比对整次推送，重命名拆成增删，避免将宿主文件移入插件目录时漏构建。
    excludes = [f":(exclude,glob){path}" for path in IGNORED]
    changed = git("diff", "--name-only", "--no-renames", before, "HEAD", "--", ".", *excludes)
    if changed.splitlines() != ["Cargo.lock"]:
        return bool(changed)

    plugins = {
        tomllib.loads(path.read_text(encoding="utf-8"))["package"]["name"]
        for path in Path("plugins").glob("*/*/Cargo.toml")
    }
    return normalized_lock(before, plugins) != normalized_lock("HEAD", plugins)


if __name__ == "__main__":
    try:
        build = needs_image(sys.argv[1])
    except (subprocess.CalledProcessError, KeyError, OSError, TypeError, ValueError) as error:
        print(f"无法确认变更范围，执行镜像构建。{error}", file=sys.stderr)
        build = True
    print("build=true" if build else "build=false")
