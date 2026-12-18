//! 将已提交的前端产物按路径排序嵌入宿主，不在 Cargo 构建时安装 Node 依赖。

use std::{env, fs, io, path::Path};

use sha2::{Digest, Sha256};

fn collect(root: &Path, directory: &Path, paths: &mut Vec<String>) -> io::Result<()> {
    println!("cargo:rerun-if-changed={}", directory.display());
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            collect(root, &entry.path(), paths)?;
        } else if kind.is_file() {
            let path = entry.path();
            let relative = path.strip_prefix(root).expect("资源位于产物目录内");
            let relative = relative
                .to_str()
                .expect("资源路径必须为 UTF-8")
                .replace('\\', "/");
            println!("cargo:rerun-if-changed={}", path.display());
            paths.push(relative);
        } else {
            return Err(io::Error::other("前端产物不能含符号链接或特殊文件"));
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let manifest = env::var_os("CARGO_MANIFEST_DIR").expect("Cargo 提供清单目录");
    let root = Path::new(&manifest).join("assets/web");
    let mut paths = Vec::new();
    collect(&root, &root, &mut paths)?;
    paths.sort();
    if !paths.iter().any(|path| path == "index.html") {
        return Err(io::Error::other(
            "缺少前端 index.html，请运行 LXSC_DX_SLOT=p1 web/rebuild",
        ));
    }
    let mut output = String::from(
        "// 由 build.rs 生成，资源路径按字典序排列。\nstatic WEB_ASSETS: &[Asset] = &[\n",
    );
    for path in paths
        .iter()
        .filter(|path| !path.ends_with(".br") && !path.ends_with(".gz"))
    {
        let bytes = fs::read(root.join(path))?;
        let digest = format!("{:x}", Sha256::digest(&bytes));
        let etag = format!("\"{}\"", &digest[..32]);
        let variant = |suffix: &str| -> io::Result<String> {
            let variant_path = format!("{path}.{suffix}");
            if !root.join(&variant_path).is_file() {
                return Ok("None".to_owned());
            }
            let variant_bytes = fs::read(root.join(&variant_path))?;
            let mut hasher = Sha256::new();
            hasher.update(suffix.as_bytes());
            hasher.update(b":");
            hasher.update(&variant_bytes);
            let digest = format!("{:x}", hasher.finalize());
            Ok(format!(
                "Some((include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/assets/web/{variant_path}\")), \"\\\"{}\\\"\"))",
                &digest[..32]
            ))
        };
        let br = variant("br")?;
        let gz = variant("gz")?;
        output.push_str(&format!(
            "    Asset {{ path: {path:?}, bytes: include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/assets/web/{path}\")), etag: {etag:?}, br: {br}, gz: {gz} }},\n"
        ));
    }
    output.push_str("];\n");
    let out_dir = env::var_os("OUT_DIR").expect("Cargo 提供输出目录");
    fs::write(Path::new(&out_dir).join("web_assets.rs"), output)
}
