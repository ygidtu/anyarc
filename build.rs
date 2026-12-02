//! 构建期注入版本指纹:`--version` 显示 git 短哈希 + 脏标记,
//! 用于判断二进制是否为最新代码(每次提交后指纹必然变化)。
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    Command::new("git")
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

fn main() {
    let commit = git(&["rev-parse", "--short=8", "HEAD"]).unwrap_or_else(|| "unknown".into());
    // 工作区有未提交改动(含未跟踪文件)→ 标记 dirty:同一提交也可能构建出不同二进制
    let dirty = git(&["status", "--porcelain"]).is_some_and(|s| !s.is_empty());
    println!("cargo:rustc-env=ANYARC_BUILD={commit}{}", if dirty { "-dirty" } else { "" });
    // HEAD/索引变化(新提交、新暂存)时重算指纹
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/index");
}
