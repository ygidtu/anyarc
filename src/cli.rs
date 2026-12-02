use std::io::{IsTerminal, Write as _};
use std::path::{Path, PathBuf};

use clap::Parser;
use unarc_rs::unified::ArchiveFormat;

use crate::backend::{self, ArchiveBackend, EntryKind, OpenOptions};
use crate::detect;
use crate::extract::{link_target_escapes, safe_join};

// ---------------------------------------------------------------- CLI

#[derive(Parser, Debug)]
#[command(name = "anyarc", version = concat!(env!("CARGO_PKG_VERSION"), " (", env!("ANYARC_BUILD"), ")"), about = "Universal archive tool: extract/test/list/create, zero external dependencies")]
pub struct Cli {
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(clap::Subcommand, Debug)]
pub enum Cmd {
    /// 解压一个或多个归档
    Extract(ExtractArgs),
    /// 只解码校验,不落盘
    Test(TestArgs),
    /// 列出归档内容
    List(ListArgs),
    /// 创建归档(白名单:tar 家族/zip/7z/单流压缩)
    Create(CreateArgs),
    /// 比较两个归档(条目名+内容哈希)
    Diff(DiffArgs),
    /// 按条目名搜索归档(substring/glob)
    Search(SearchArgs),
    /// 转换归档格式(读任意支持格式,写 create 白名单)
    Repack(RepackArgs),
    /// 打印格式支持表
    Formats,
    /// 生成 shell 补全脚本(bash/zsh/fish/elvish/powershell)
    Completions(CompletionsArgs),
    /// 输出 man page(roff,可 `anyarc man | man -l -`)
    Man,
}

#[derive(clap::Args, Debug)]
pub struct CompletionsArgs {
    /// 目标 shell
    #[arg(value_enum)]
    pub shell: clap_complete::Shell,
}

#[derive(clap::Args, Debug)]
pub struct CommonArgs {
    /// 归档路径(多卷只需给出第一个/最后一个,自动聚合)
    pub archives: Vec<PathBuf>,
    /// 密码(缺省:ANYARC_PASSWORD 环境变量,或 tty 隐藏输入)
    #[arg(short = 'p', long)]
    pub password: Option<String>,
    /// 覆盖已存在文件(默认不覆盖并告警)
    #[arg(long)]
    pub overwrite: bool,
    /// 条目名编码修复(如 gbk):未标 UTF-8 的名字按 cp437→指定编码重解码
    #[arg(short = 'e', long)]
    pub encoding: Option<String>,
    /// 单条目解压上限(字节数或带单位如 4G/500M;0=不限;默认 4GiB)
    #[arg(long, value_parser = parse_size)]
    pub max_entry_size: Option<u64>,
    /// 整档解压总量上限(字节数或带单位如 30G;0=不限;默认 32GiB,声明总长更大时自动放大)
    #[arg(long, value_parser = parse_size)]
    pub max_total_size: Option<u64>,
    /// 安静模式
    #[arg(short = 'q', long)]
    pub quiet: bool,
}

/// 大小参数:纯字节数或带单位后缀(K/M/G/T,大小写不限,二进制换算;
/// 兼容 KiB/GiB 写法与尾随 B)。0 = 不限。
fn parse_size(s: &str) -> Result<u64, String> {
    let t = s.trim();
    if t.is_empty() {
        return Err("无效大小: (空)".to_string());
    }
    let lower = t.to_ascii_lowercase();
    let body = lower.strip_suffix("ib").or_else(|| lower.strip_suffix('b')).unwrap_or(lower.as_str());
    let (num, mul): (&str, u64) = match body.chars().last() {
        Some('k') => (&body[..body.len() - 1], 1 << 10),
        Some('m') => (&body[..body.len() - 1], 1 << 20),
        Some('g') => (&body[..body.len() - 1], 1 << 30),
        Some('t') => (&body[..body.len() - 1], 1 << 40),
        Some(c) if c.is_ascii_digit() => (body, 1),
        _ => return Err(format!("无效大小: {s}")),
    };
    let v: u64 = num.trim().parse().map_err(|_| format!("无效大小: {s}"))?;
    v.checked_mul(mul).ok_or_else(|| format!("大小溢出: {s}"))
}

#[derive(clap::Args, Debug)]
pub struct ExtractArgs {
    #[command(flatten)]
    pub common: CommonArgs,
    /// 输出目录(默认当前目录)
    #[arg(short = 'o', long, default_value = ".")]
    pub out: PathBuf,
    /// 递归解压:解出的文件若仍是可识别归档,继续向内解一层(中间归档移除)
    #[arg(short = 'r', long)]
    pub recursive: bool,
    /// 智能扁平:解压内容若被同名顶层目录包裹(book/book/)则合并一层;配合 --recursive
    #[arg(long)]
    pub smart: bool,
}

#[derive(clap::Args, Debug)]
pub struct TestArgs {
    #[command(flatten)]
    pub common: CommonArgs,
}

#[derive(clap::Args, Debug)]
pub struct ListArgs {
    #[command(flatten)]
    pub common: CommonArgs,
    /// 详细模式(大小/时间/加密/格式)
    #[arg(short = 'l', long)]
    pub long: bool,
    /// JSON 输出
    #[arg(long)]
    pub json: bool,
}

#[derive(clap::Args, Debug)]
pub struct CreateArgs {
    /// 第 1 个参数 = 输出归档(格式由扩展名判定),其余 = 输入文件/目录
    pub targets: Vec<PathBuf>,
    /// 密码(仅 zip:WinZip AES-256)
    #[arg(short = 'p', long)]
    pub password: Option<String>,
    /// 覆盖已存在的输出文件
    #[arg(long)]
    pub overwrite: bool,
    /// 安静模式
    #[arg(short = 'q', long)]
    pub quiet: bool,
}

#[derive(clap::Args, Debug)]
pub struct DiffArgs {
    /// 两个归档(恰好 2 个)
    pub archives: Vec<PathBuf>,
    /// 密码(读加密归档用;两档共用)
    #[arg(short = 'p', long)]
    pub password: Option<String>,
    /// 条目名编码修复
    #[arg(short = 'e', long)]
    pub encoding: Option<String>,
    /// JSON 输出(only_a/only_b/differ 数组)
    #[arg(long)]
    pub json: bool,
    #[arg(short = 'q', long)]
    pub quiet: bool,
}

#[derive(clap::Args, Debug)]
pub struct SearchArgs {
    /// 匹配式:含 * 或 ? 按 glob,否则子串匹配
    pub pattern: String,
    pub archives: Vec<PathBuf>,
    #[arg(short = 'p', long)]
    pub password: Option<String>,
    #[arg(short = 'e', long)]
    pub encoding: Option<String>,
    /// 忽略大小写
    #[arg(short = 'i', long)]
    pub ignore_case: bool,
    /// JSON 输出(每条命中一行对象)
    #[arg(long)]
    pub json: bool,
    #[arg(short = 'q', long)]
    pub quiet: bool,
}

#[derive(clap::Args, Debug)]
pub struct RepackArgs {
    /// 源归档(L1–L3 支持格式)
    pub src: PathBuf,
    /// 目标归档(格式由扩展名判定,create 白名单)
    pub dst: PathBuf,
    /// 密码(源为加密归档时必需;目标密码仅 zip AES)
    #[arg(short = 'p', long)]
    pub password: Option<String>,
    /// 目标加密密码(与 -p 分开:解源/写目标可用同一 -p;此选项只作用于写)
    #[arg(long)]
    pub encrypt: Option<String>,
    #[arg(long)]
    pub overwrite: bool,
    #[arg(short = 'q', long)]
    pub quiet: bool,
}

// ---------------------------------------------------------------- 公共流程

/// 探测 + 告警(偏移 zip)。
fn detect_with_warning(path: &Path, quiet: bool) -> anyhow::Result<detect::Detected> {
    let det = detect::detect(path)
        .map_err(|e| anyhow::anyhow!("探测失败 {}: {e}", path.display()))?
        .ok_or_else(|| anyhow::anyhow!("无法识别归档格式: {}", path.display()))?;
    if matches!(det.kind, detect::Known::Unarc(_)) && det.prefix_bytes > 0 && !quiet {
        eprintln!(
            "检测到 {} 字节前置数据(疑似伪装/SFX),条目名偏移已自动修正: {}",
            det.prefix_bytes,
            path.display()
        );
    }
    Ok(det)
}

/// 打开归档;若含加密条目且无密码,交互式获取并做探针验证。
pub fn open_verified(path: &Path, det: &detect::Detected, common: &CommonArgs) -> anyhow::Result<Box<dyn ArchiveBackend>> {
    let mut opts = open_opts(common, path);
    let mut ar = backend::open(path, det, &opts)?;

    // 是否含加密条目:先扫一遍条目(全 skip)
    let has_encrypted = scan_encrypted(ar.as_mut())?;
    if !has_encrypted {
        return reopen(path, det, &opts);
    }

    // 需要密码:CLI → env → tty
    let explicit = opts.password.is_some();
    if opts.password.is_none() {
        opts.password = std::env::var("ANYARC_PASSWORD").ok().filter(|s| !s.is_empty());
    }
    let tty = std::io::stdin().is_terminal();
    let mut attempts = 0usize;
    loop {
        attempts += 1;
        if opts.password.is_none() {
            if !tty {
                anyhow::bail!("归档含加密条目,且无密码可用(用 --password 或 ANYARC_PASSWORD)");
            }
            eprint!("请输入密码 [{}]: ", path.display());
            let p = rpassword::read_password().map_err(|e| anyhow::anyhow!("{e}"))?;
            if p.is_empty() {
                return Err(anyhow::anyhow!("空密码已取消"));
            }
            opts.password = Some(p);
        }
        // 探针:重开 + 顺序就地读第一个加密条目(CRC 校验)
        match probe_password(path, det, &opts) {
            Ok(()) => return reopen(path, det, &opts),
            Err(e) => {
                if explicit {
                    let _ = e;
                    return Err(anyhow::anyhow!("密码错误(解密校验失败)"));
                }
                if attempts >= 3 {
                    let _ = e;
                    return Err(anyhow::anyhow!("密码验证失败(已重试 3 次)"));
                }
                eprintln!("密码无效(解密校验失败),请重试");
                opts.password = None;
            }
        }
    }
}

fn open_opts(common: &CommonArgs, path: &Path) -> OpenOptions {
    let mut o = OpenOptions {
        password: common.password.clone().or_else(|| std::env::var("ANYARC_PASSWORD").ok().filter(|s| !s.is_empty())),
        ..Default::default()
    };
    if let Some(v) = common.max_entry_size {
        o.max_entry_size = if v == 0 { None } else { Some(v) };
    }
    // 总量防线收归顶层(extract 的 auto_total_budget + 逐条目检查):
    // 后端(如 unarc)内部按"剩余预算"拒绝会给出无法理解的英文报错,且无法自动放大
    o.max_total_size = None;
    // 单流压缩格式:解压目标名 = 去扩展名(与 patool 语义一致)
    let det_fmt = ArchiveFormat::from_path(path);
    if let Some(f) = det_fmt.filter(|f| is_single_stream(*f)) {
        o.single_file_name = single_target_name(path, f);
    }
    o
}

fn is_single_stream(f: ArchiveFormat) -> bool {
    matches!(f, ArchiveFormat::Gz | ArchiveFormat::Bz2 | ArchiveFormat::Xz | ArchiveFormat::Zst | ArchiveFormat::Z)
}

/// 单流格式解压后的目标文件名:按扩展名剥离(.tgz → .tar 保留;foo.gz → foo)。
fn single_target_name(path: &Path, _f: ArchiveFormat) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let lower = name.to_lowercase();
    let lower = lower.strip_suffix(".foo").unwrap_or(&lower);
    for suf in [".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst", ".tar.Z", ".tgz", ".tbz2", ".txz", ".tzst"] {
        if lower.ends_with(suf) {
            return Some(name[..name.len() - suf.len()].to_string());
        }
    }
    if let Some(stem) = lower.rsplit_once('.') {
        let stem_len = stem.0.len();
        if !stem.1.is_empty() && stem_len > 0 {
            return Some(name[..stem_len].to_string());
        }
    }
    None
}

fn scan_encrypted(ar: &mut dyn ArchiveBackend) -> anyhow::Result<bool> {
    while let Some(e) = ar.next_entry()? {
        if e.encrypted {
            return Ok(true);
        }
        ar.skip_current()?;
    }
    Ok(false)
}

fn reopen(path: &Path, det: &detect::Detected, opts: &OpenOptions) -> anyhow::Result<Box<dyn ArchiveBackend>> {
    backend::open(path, det, opts)
}

/// 密码探针:重新打开并顺序就地读第一个 <1MiB 加密条目(CRC 校验)。
/// 不能"记录候选稍后再读":ARJ 等顺序流后端 skip 过位置后无法回读。
fn probe_password(path: &Path, det: &detect::Detected, opts: &OpenOptions) -> anyhow::Result<()> {
    let mut probe_opts = opts.clone();
    probe_opts.verify_crc = true;
    let mut ar = reopen(path, det, &probe_opts)?;
    while let Some(e) = ar.next_entry()? {
        if e.encrypted && e.size < 1 << 20 {
            ar.read_current()?; // 错误密码 → 解密/CRC 失败
            return Ok(());
        }
        ar.skip_current()?;
    }
    Ok(())
}

// ---------------------------------------------------------------- 名字修复

/// 应用 --encoding:cp437 字节 → 指定编码。仅对含非 ASCII 字符的名字生效。
fn fixed_name(raw: &str, enc: Option<&'static encoding_rs::Encoding>) -> String {
    let Some(enc) = enc else { return raw.to_string() };
    if raw.is_ascii() {
        return raw.to_string();
    }
    // 名字含非 ASCII 才处理;先按 cp437 编回字节。
    // 不可逆的名字(非 cp437 乱码,例如本就是正确 UTF-8)保持原样,避免误伤。
    let Some(bytes) = crate::cp437::try_encode_str(raw) else {
        return raw.to_string();
    };
    let (cow, _, _) = enc.decode(&bytes);
    cow.into_owned()
}

// ---------------------------------------------------------------- 命令实现

pub fn cmd_extract(args: &ExtractArgs) -> anyhow::Result<u8> {
    let enc = args.common.encoding.as_deref().map(lookup_encoding).transpose()?;
    let recursive = args.recursive;
    let mut failures = 0;
    let mut consumed: std::collections::HashSet<PathBuf> = Default::default();
    for path in &args.common.archives {
        let canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if consumed.contains(&canon) {
            if !args.common.quiet {
                eprintln!("跳过 {path:?}:已处理过(同一档案或卷集的重复参数)");
            }
            continue;
        }
        let det = detect_with_warning(path, args.common.quiet)?;
        let mut ar = open_verified(path, &det, &args.common)?;
        for cp in ar.consumed_paths() {
            consumed.insert(cp);
        }
        consumed.insert(canon.clone());
        // 归档头里没有权限信息时(zip/tar 家族),额外读一遍文件头补上
        let modes = if ar.provides_mode() {
            Default::default()
        } else {
            crate::extract::mode_map(path, &det)
        };
        match extract_one(ar.as_mut(), path, args, enc, &args.out, false, &modes) {
            Err(e) => {
                eprintln!("错误: {}: {e:#}", path.display());
                failures += 1;
            }
            Ok(written) => {
                let written = if args.smart {
                    crate::extract::smart_adjust(&args.out, written)
                } else {
                    written
                };
                if recursive {
                    peel_nested(&written, args, enc, 1)?;
                }
            }
        }
    }
    Ok(if failures == 0 { 0 } else { 1 })
}

/// 递归解压上限(层):防自嵌循环/异常深链(zip 内再放同名 zip 等)。
const MAX_RECURSE_DEPTH: usize = 16;

/// 对刚解出的文件逐个识别:仍是压缩包 → 就地继续向内解压,成功后移除
/// 该中间压缩包;普通文件(识别不出压缩包格式)原样保留。
/// 自嵌循环由两层机制兜底:深度上限告警 + 同名条目覆盖策略跳过(inner 为空即停)。
fn peel_nested(files: &[PathBuf], args: &ExtractArgs, enc: Option<&'static encoding_rs::Encoding>, depth: usize) -> anyhow::Result<()> {
    if depth > MAX_RECURSE_DEPTH {
        eprintln!("警告: 已经深入解压 {MAX_RECURSE_DEPTH} 层,停止(疑似压缩包自我嵌套)");
        return Ok(());
    }
    for f in files {
        let det = match detect::detect(f) {
            Ok(Some(d)) => d,
            // 识别不出压缩包格式 → 普通文件;探测 IO 错误同样按普通文件保留
            _ => continue,
        };
        let dest = f.parent().unwrap_or(Path::new(".")).to_path_buf();
        let extracted = open_verified(f, &det, &args.common).and_then(|mut ar| {
            let modes = if ar.provides_mode() {
                Default::default()
            } else {
                crate::extract::mode_map(f, &det)
            };
            extract_one(ar.as_mut(), f, args, enc, &dest, true, &modes)
        });
        match extracted {
            Ok(inner) if !inner.is_empty() => {
                // 解出真实内容才移除中间压缩包;空产物(被覆盖策略跳过等)保留原文件
                std::fs::remove_file(f).map_err(|e| anyhow::anyhow!("删除中间压缩包 {}: {e}", f.display()))?;
                let inner = if args.smart {
                    crate::extract::smart_adjust(&dest, inner)
                } else {
                    inner
                };
                if !args.common.quiet {
                    eprintln!("继续解压 {}:得到 {} 个文件(已删除中间压缩包,第 {depth} 层)", f.display(), inner.len());
                }
                peel_nested(&inner, args, enc, depth + 1)?;
            }
            Ok(_) => {}
            Err(e) => {
                // 内层解压失败:保留该文件为普通文件,不影响其余条目
                eprintln!("警告: 跳过继续解压 {}: {e:#}", f.display());
            }
        }
    }
    Ok(())
}

/// 人类可读大小(报错/摘要用):TiB/GiB/MiB/KiB 保留 1 位小数,小于 1KiB 显字节。
fn fmt_size(n: u64) -> String {
    const UNITS: [(u64, &str); 4] = [(1 << 40, "TiB"), (1 << 30, "GiB"), (1 << 20, "MiB"), (1 << 10, "KiB")];
    for (u, name) in UNITS {
        if n >= u {
            return format!("{:.1} {}", n as f64 / u as f64, name);
        }
    }
    format!("{n} B")
}

/// 写盘总预算决策:用户显式 --max-total-size 优先(0=不限);未指定时,
/// 声明总长可知的档案自动放大到至少覆盖声明总量(诚实大档案不误伤;
/// 声明造假由逐条目预检与写后累计检查兜住),总长未知保持默认 32 GiB。
fn auto_total_budget(user: Option<u64>, declared: Option<u64>) -> u64 {
    const DEFAULT: u64 = 32 << 30;
    match user {
        Some(0) => u64::MAX,
        Some(v) => v,
        None => declared.unwrap_or(0).max(DEFAULT),
    }
}

fn extract_one(
    ar: &mut dyn ArchiveBackend,
    path: &Path,
    args: &ExtractArgs,
    enc: Option<&'static encoding_rs::Encoding>,
    dest: &Path,
    nested: bool,
    modes: &std::collections::HashMap<String, u32>,
) -> anyhow::Result<Vec<PathBuf>> {
    std::fs::create_dir_all(dest)?;
    let single = ar.is_single_file();
    let show_bar = crate::extract::is_tty() && !args.common.quiet;
    // 跨条目累计写盘预算:用户显式值优先(0=不限);未指定时,声明总长可知的
    // 诚实档案自动放大到覆盖声明总量(大档案不误伤),总长未知保持默认 32 GiB
    let total_cap = auto_total_budget(args.common.max_total_size, ar.total_uncompressed());
    let mut total_written: u64 = 0;
    let mut n_file = 0usize;
    let mut n_dir = 0usize;
    let mut n_skipped = 0usize;
    let mut n_overwrite_skip = 0usize;
    // 落盘的常规文件路径(供 --recursive 逐层探测嵌套归档)
    let mut written: Vec<PathBuf> = Vec::new();
    // 总长已知(RAR/自写容器可枚举)→ pv 风格 bar+百分比+ETA;未知 → spinner
    let mut bar = match ar.total_uncompressed() {
        Some(t) if t > 0 => crate::progress::ExtractBar::new_sized(show_bar && !single, t),
        _ => crate::progress::ExtractBar::new(show_bar && !single),
    };
    // 捐赠者尚未出现的硬链接(pass 2 处理;cpio 允许 dup 排在数据条目之前)
    let mut deferred_links: Vec<(std::path::PathBuf, String)> = Vec::new();

    while let Some(entry) = ar.next_entry()? {
        let name = fixed_name(&entry.name, enc);
        match entry.kind {
            EntryKind::Directory => {
                if let Some(p) = safe_join(dest, &name) {
                    if !single {
                        std::fs::create_dir_all(&p)?;
                        let m = entry.mode.or_else(|| modes.get(&crate::extract::norm_entry_name(&name)).copied());
                        crate::extract::set_mode(&p, m);
                        n_dir += 1;
                    }
                } else {
                    n_skipped += 1;
                }
                ar.skip_current()?;
            }
            EntryKind::File => {
                let Some(p) = safe_join(dest, &name) else {
                    n_skipped += 1;
                    ar.skip_current()?;
                    continue;
                };
                // 自引用条目(解出目标即归档文件本身):流式读会先截断数据源,必须跳过。
                // 词法相等或两者均存在时 canonical 相等(覆盖 ./x vs x 等场景)。
                let self_ref = p.components().eq(path.components()) || {
                    p.exists() && p.canonicalize().is_ok_and(|a| path.canonicalize().is_ok_and(|b| a == b))
                };
                if self_ref {
                    eprintln!("警告: 跳过 {name}(它和压缩包本身同名,继续解压会覆盖数据源)");
                    n_skipped += 1;
                    ar.skip_current()?;
                    continue;
                }
                if p.exists() && !args.common.overwrite {
                    n_overwrite_skip += 1;
                    ar.skip_current()?;
                    continue;
                }
                // 预算预检(写前):按条目声明大小判断,避免大条目整条写出后才发现超预算
                if total_written.saturating_add(entry.size) > total_cap {
                    anyhow::bail!(
                        "解压总大小超过上限:已解出 {},本条目({name})还需 {},预算 {};用 --max-total-size 调大(如 50G),0=不限",
                        fmt_size(total_written),
                        fmt_size(entry.size),
                        fmt_size(total_cap)
                    );
                }
                bar.entry(&name);
                if let Some(parent) = p.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                crate::extract::ensure_writable(&p); // 上次还原的只读 mode 不挡住重写
                let mut f = std::fs::File::create(&p)?;
                let res = (|| -> anyhow::Result<u64> {
                    if single {
                        // pv 风格:总长已知 → 进度条+百分比+ETA;未知 → 字节+速率+用时。
                        let pv = crate::progress::BytesBar::new(show_bar, "解压", (entry.size > 0).then_some(entry.size));
                        let mut w = pv.wrap(&mut f);
                        let n = ar.read_current_to(&mut w)?; // 读后条目已消费
                        drop(w);
                        pv.finish();
                        Ok(n)
                    } else {
                        let mut w = bar.wrap(&mut f);
                        let n = ar.read_current_to(&mut w)?;
                        drop(w);
                        Ok(n)
                    }
                })();
                drop(f);
                if res.is_err() {
                    let _ = std::fs::remove_file(&p); // 解压失败不留半成品
                }
                let n = res?;
                total_written += n;
                if total_written > total_cap {
                    anyhow::bail!(
                        "解压总大小超过上限:实际写出 {} 已超过预算 {}(档案声明与实际不符?);用 --max-total-size 调大,0=不限",
                        fmt_size(total_written),
                        fmt_size(total_cap)
                    );
                }
                let m = entry.mode.or_else(|| modes.get(&crate::extract::norm_entry_name(&name)).copied());
                crate::extract::set_mode(&p, m);
                n_file += 1;
                written.push(p);
            }
            EntryKind::Symlink => {
                let Some(target) = entry.link_target else {
                    n_skipped += 1;
                    ar.skip_current()?;
                    continue;
                };
                let Some(p) = safe_join(dest, &name) else {
                    n_skipped += 1;
                    ar.skip_current()?;
                    continue;
                };
                if let Some(parent) = p.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                if link_target_escapes(dest, p.parent().unwrap_or(dest), &target) {
                    eprintln!("警告: 符号链接逃逸已跳过: {name} -> {target}");
                    n_skipped += 1;
                    ar.skip_current()?;
                    continue;
                }
                #[cfg(unix)]
                {
                    let _ = std::fs::remove_file(&p);
                    std::os::unix::fs::symlink(&target, &p)?;
                }
                #[cfg(not(unix))]
                {
                    let _ = target;
                    n_skipped += 1;
                }
                ar.skip_current()?;
            }
            EntryKind::HardLink => {
                // 真实硬链接:link_target 是归档内另一条目路径,解到 dest 下同一位置
                // 即得磁盘硬链接(共享 inode);目标不存在/平台不支持时降级为写内容。
                let Some(p) = safe_join(dest, &name) else {
                    n_skipped += 1;
                    ar.skip_current()?;
                    continue;
                };
                if p.exists() && !args.common.overwrite {
                    n_overwrite_skip += 1;
                    ar.skip_current()?;
                    continue;
                }
                let mut linked = false;
                if let Some(tgt) = entry.link_target.as_deref() {
                    if let Some(tp) = safe_join(dest, tgt) {
                        if tp.is_file() {
                            if let Some(parent) = p.parent() {
                                std::fs::create_dir_all(parent)?;
                            }
                            let _ = std::fs::remove_file(&p);
                            if std::fs::hard_link(&tp, &p).is_ok() {
                                linked = true;
                                n_file += 1;
                            }
                        }
                    }
                }
                if linked {
                    ar.skip_current()?;
                } else if entry.link_target.is_some() && !std::fs::File::open(&p).is_ok_and(|f| f.metadata().is_ok_and(|m| m.len() > 0)) {
                    // 捐赠者还没被解出(或本就 0 字节):记下,主循环后 pass 2 再链接
                    deferred_links.push((p, entry.link_target.clone().unwrap()));
                    ar.skip_current()?;
                } else {
                    // 降级路径:流式读内容写普通文件(保持可读性优先)
                    bar.entry(&name);
                    if let Some(parent) = p.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    crate::extract::ensure_writable(&p);
                    let mut f = std::fs::File::create(&p)?;
                    let mut w = bar.wrap(&mut f);
                    let n = ar.read_current_to(&mut w)?;
                    drop(w);
                    drop(f);
                    total_written += n;
                    if total_written > total_cap {
                        anyhow::bail!(
                        "解压总大小超过上限:实际写出 {} 已超过预算 {}(档案声明与实际不符?);用 --max-total-size 调大,0=不限",
                        fmt_size(total_written),
                        fmt_size(total_cap)
                    );
                    }
                    let m = entry.mode.or_else(|| modes.get(&crate::extract::norm_entry_name(&name)).copied());
                    crate::extract::set_mode(&p, m);
                    n_file += 1;
                    written.push(p);
                }
            }
            EntryKind::Special => {
                n_skipped += 1;
                ar.skip_current()?;
            }
        }
    }
    // pass 2:早于捐赠者出现的硬链接,此时按磁盘路径再试一次
    for (p, tgt) in deferred_links {
        let tp = match safe_join(dest, &tgt) {
            Some(t) => t,
            None => {
                n_skipped += 1;
                continue;
            }
        };
        if tp.is_file() {
            let _ = std::fs::remove_file(&p);
            if std::fs::hard_link(&tp, &p).is_ok() {
                n_file += 1;
                continue;
            }
        }
        // 捐赠者最终仍不存在:按 cpio 语义写空文件(不阻塞后续)
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&p, b"")?;
        n_file += 1;
    }
    bar.finish();
    if !nested && !args.common.quiet && crate::extract::is_tty() {
        eprintln!("解压完成: {} 个文件, {} 个目录({})", n_file, n_dir, path.display());
    }
    if n_skipped > 0 {
        eprintln!("警告: 已跳过 {} 个危险路径或特殊文件(安全保护)", n_skipped);
    }
    if n_overwrite_skip > 0 && !args.common.quiet {
        eprintln!("提示: {} 个已存在文件未覆盖(用 --overwrite 强制)", n_overwrite_skip);
    }
    Ok(written)
}

pub fn cmd_test(args: &TestArgs) -> anyhow::Result<u8> {
    let mut failures = 0;
    for path in &args.common.archives {
        let det = detect_with_warning(path, args.common.quiet)?;
        let mut ar = open_verified(path, &det, &args.common)?;
        match test_one(ar.as_mut(), !args.common.quiet) {
            Ok(files) => {
                if !args.common.quiet {
                    println!("OK: {} ({files} 个条目全部解码+CRC校验通过)", path.display());
                }
            }
            Err(e) => {
                eprintln!("错误: {}: {e:#}", path.display());
                failures += 1;
            }
        }
    }
    Ok(if failures == 0 { 0 } else { 1 })
}

fn test_one(ar: &mut dyn ArchiveBackend, verbose: bool) -> anyhow::Result<usize> {
    let mut files = 0usize;
    let bar = crate::progress::EntryBar::new(crate::extract::is_tty() && verbose, "测试");
    while let Some(e) = ar.next_entry()? {
        if e.kind == EntryKind::Directory {
            ar.skip_current()?;
            continue;
        }
        bar.message(e.name.clone());
        ar.read_current()?;
        bar.inc();
        files += 1;
    }
    bar.finish();
    Ok(files)
}

pub fn cmd_list(args: &ListArgs) -> anyhow::Result<u8> {
    let enc = args.common.encoding.as_deref().map(lookup_encoding).transpose()?;
    for path in &args.common.archives {
        let det = detect_with_warning(path, args.common.quiet)?;
        // list 只需元数据:不跑密码探针(加密 zip 中央目录本身明文;
        // 7z 头加密时 backend::open 自会要求密码并报错)。
        let opts = open_opts(&args.common, path);
        let mut ar = backend::open(path, &det, &opts)?;
        if args.json {
            println!("{{\"archive\":\"{}\",\"format\":\"{}\",\"entries\":[", path.display(), ar.format().name());
        }
        let mut first = true;
        while let Some(e) = ar.next_entry()? {
            let name = fixed_name(&e.name, enc);
            if args.json {
                if !first {
                    println!(",");
                }
                first = false;
                print!(
                    "  {{\"name\":\"{}\",\"kind\":\"{}\",\"size\":{},\"encrypted\":{}{}",
                    json_escape(&name),
                    kind_str(e.kind),
                    e.size,
                    e.encrypted,
                    time_json(e.mtime_epoch)
                );
            } else if args.long {
                // 解压后尺寸未知(deb/rpm 内嵌压缩流)时退显 packed 尺寸
                let shown = if e.size > 0 { e.size } else { e.compressed_size };
                println!(
                    "{:>10}  {}  {:<10} {}{}",
                    shown,
                    time_str(e.mtime_epoch),
                    e.method,
                    if e.encrypted { "*" } else { " " },
                    name
                );
            } else {
                println!("{name}");
            }
            ar.skip_current()?;
        }
        if args.json {
            println!("\n]}}");
        }
    }
    Ok(0)
}

fn kind_str(k: EntryKind) -> &'static str {
    match k {
        EntryKind::File => "file",
        EntryKind::Directory => "dir",
        EntryKind::Symlink => "symlink",
        EntryKind::HardLink => "hardlink",
        EntryKind::Special => "special",
    }
}

/// epoch → UTC 日历(Howard Hinnant civil_from_days)。
fn epoch_civil(e: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (e / 86400) as i64;
    let sod = e % 86400;
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d, (sod / 3600) as u32, (sod % 3600 / 60) as u32, (sod % 60) as u32)
}

fn time_str(t: Option<u64>) -> String {
    match t {
        Some(e) => {
            let (y, m, d, hh, mm, _) = epoch_civil(e);
            format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}")
        }
        None => "-".to_string(),
    }
}

fn time_json(t: Option<u64>) -> String {
    match t {
        Some(e) => {
            let (y, m, d, hh, mm, ss) = epoch_civil(e);
            format!(",\"mtime\":\"{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}\"")
        }
        None => String::new(),
    }
}

fn json_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r").replace('\t', "\\t")
}

fn lookup_encoding(name: &str) -> anyhow::Result<&'static encoding_rs::Encoding> {
    encoding_rs::Encoding::for_label(name.as_bytes())
        .ok_or_else(|| anyhow::anyhow!("未知编码标签: {name}(试试 gbk / big5 / shift_jis / windows-1251)"))
}

/// 归档内容摘要:条目名 → 值指纹(dir / link:target / special / sha256:hex)。
/// 同名重复条目(追加式归档)若指纹不一致记为 "dup"。
fn archive_digest(
    path: &Path,
    password: Option<String>,
    enc: Option<&'static encoding_rs::Encoding>,
    quiet: bool,
) -> anyhow::Result<std::collections::BTreeMap<String, String>> {
    use sha2::Digest as _;
    let det = detect_with_warning(path, quiet)?;
    let password = password.or_else(|| std::env::var("ANYARC_PASSWORD").ok().filter(|s| !s.is_empty()));
    let opts = OpenOptions {
        password,
        verify_crc: true,
        max_entry_size: Some(4 << 30),
        // 总量防线在 extract 顶层;此处逐条目哈希,后端内部总预算只会造成英文报错
        max_total_size: None,
        ..Default::default()
    };
    let mut ar = backend::open(path, &det, &opts)?;
    let mut map = std::collections::BTreeMap::new();
    while let Some(e) = ar.next_entry()? {
        let name = fixed_name(&e.name, enc);
        let val = match e.kind {
            EntryKind::Directory => "dir".to_string(),
            EntryKind::Symlink | EntryKind::HardLink => format!("link:{}", e.link_target.clone().unwrap_or_default()),
            EntryKind::Special => "special".to_string(),
            EntryKind::File => {
                let data = ar.read_current()?;
                let mut h = sha2::Sha256::new();
                h.update(&data);
                let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
                format!("sha256:{hex}")
            }
        };
        match map.get(&name) {
            None => {
                map.insert(name, val);
            }
            Some(old) if *old != val => {
                map.insert(name, "dup".into());
            }
            _ => {}
        }
        // File 分支已 read_current 消费;其余条目必须显式 skip 才能前进
        if !matches!(e.kind, EntryKind::File) {
            ar.skip_current()?;
        }
    }
    Ok(map)
}

pub fn cmd_diff(args: &DiffArgs) -> anyhow::Result<u8> {
    if args.archives.len() != 2 {
        eprintln!("用法: anyarc diff <归档A> <归档B>");
        return Ok(2);
    }
    let enc = args.encoding.as_deref().map(lookup_encoding).transpose()?;
    let a = archive_digest(&args.archives[0], args.password.clone(), enc, args.quiet)?;
    let b = archive_digest(&args.archives[1], args.password.clone(), enc, args.quiet)?;
    let only_a: Vec<&String> = a.iter().filter(|(k, _)| !b.contains_key(*k)).map(|(k, _)| k).collect();
    let only_b: Vec<&String> = b.iter().filter(|(k, _)| !a.contains_key(*k)).map(|(k, _)| k).collect();
    let differ: Vec<&String> = a
        .iter()
        .filter(|(k, va)| b.get(*k).is_some_and(|vb| vb.as_str() != va.as_str()))
        .map(|(k, _)| k)
        .collect();
    let diffs = only_a.len() + only_b.len() + differ.len();
    if args.json {
        let arr = |v: &[&String]| -> String {
            v.iter().map(|k| format!("\"{}\"", json_escape(k))).collect::<Vec<_>>().join(",")
        };
        println!(
            "{{\"same\":{},\"only_a\":[{}],\"only_b\":[{}],\"differ\":[{}]}}",
            diffs == 0,
            arr(&only_a),
            arr(&only_b),
            arr(&differ)
        );
    } else {
        for k in only_a {
            println!("只在 A: {k}");
        }
        for k in only_b {
            println!("只在 B: {k}");
        }
        for k in differ {
            println!("内容不同: {k}");
        }
        if diffs == 0 && !args.quiet {
            eprintln!("两个归档内容一致({} 个条目)", a.len());
        }
    }
    if diffs == 0 {
        Ok(0)
    } else {
        Ok(1) // 有差异(与 diff 命令语义一致)
    }
}

/// 极简 glob(仅 `*` 与 `?`,迭代回溯);不含通配符时按子串。
fn name_match(pattern: &str, name: &str, icase: bool) -> bool {
    let (p, s) = if icase {
        (pattern.to_lowercase(), name.to_lowercase())
    } else {
        (pattern.to_string(), name.to_string())
    };
    if !p.contains('*') && !p.contains('?') {
        return s.contains(&p);
    }
    let pc: Vec<char> = p.chars().collect();
    let sc: Vec<char> = s.chars().collect();
    let (mut pi, mut si) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut star_si = 0usize;
    while si < sc.len() {
        if pi < pc.len() && (pc[pi] == '?' || pc[pi] == sc[si]) {
            pi += 1;
            si += 1;
        } else if pi < pc.len() && pc[pi] == '*' {
            star = Some(pi);
            star_si = si;
            pi += 1;
        } else if let Some(sp) = star {
            pi = sp + 1;
            star_si += 1;
            si = star_si;
        } else {
            return false;
        }
    }
    while pi < pc.len() && pc[pi] == '*' {
        pi += 1;
    }
    pi == pc.len()
}

pub fn cmd_search(args: &SearchArgs) -> anyhow::Result<u8> {
    if args.archives.is_empty() {
        eprintln!("用法: anyarc search <pattern> <归档>...");
        return Ok(2);
    }
    let enc = args.encoding.as_deref().map(lookup_encoding).transpose()?;
    let mut hits = 0usize;
    for path in &args.archives {
        let det = detect_with_warning(path, args.quiet)?;
        let password = args.password.clone().or_else(|| std::env::var("ANYARC_PASSWORD").ok().filter(|s| !s.is_empty()));
        let opts = OpenOptions {
            password,
            // 只枚举条目名,不需要总量预算(见 open_opts 同理)
            max_total_size: None,
            ..Default::default()
        };
        let mut ar = backend::open(path, &det, &opts)?;
        while let Some(e) = ar.next_entry()? {
            let name = fixed_name(&e.name, enc);
            if name_match(&args.pattern, &name, args.ignore_case) {
                if args.json {
                    println!(
                        "{{\"archive\":\"{}\",\"entry\":\"{}\",\"size\":{},\"kind\":\"{}\"}}",
                        json_escape(&path.display().to_string()),
                        json_escape(&name),
                        e.size,
                        kind_str(e.kind)
                    );
                } else {
                    println!("{}: {}", path.display(), name);
                }
                hits += 1;
            }
            ar.skip_current()?;
        }
    }
    Ok(if hits > 0 { 0 } else { 1 }) // grep 语义:命中 0,未命中 1
}

pub fn cmd_create(args: &CreateArgs) -> anyhow::Result<u8> {
    if args.targets.len() < 2 {
        eprintln!("用法: anyarc create <输出归档> <文件/目录>...(格式白名单见 anyarc formats)");
        return Ok(2); // 用法错误
    }
    let out = &args.targets[0];
    let inputs = &args.targets[1..];
    let env_pw = std::env::var("ANYARC_PASSWORD").ok().filter(|s| !s.is_empty());
    let password = args.password.as_deref().or(env_pw.as_deref());
    let n = crate::create::create(&crate::create::CreateOptions {
        out,
        inputs,
        password,
        overwrite: args.overwrite,
        progress: !args.quiet,
    })?;
    if !args.quiet {
        eprintln!("已创建 {}({} bytes)← {} 个输入条目", out.display(), n, inputs.len());
    }
    Ok(0)
}

pub fn cmd_repack(args: &RepackArgs) -> anyhow::Result<u8> {
    let env_pw = std::env::var("ANYARC_PASSWORD").ok().filter(|s| !s.is_empty());
    let password = args.password.as_deref().or(env_pw.as_deref());
    let n = crate::create::repack(&crate::create::RepackOptions {
        src: &args.src,
        dst: &args.dst,
        password,
        write_password: args.encrypt.as_deref(),
        overwrite: args.overwrite,
        progress: !args.quiet,
    })?;
    if !args.quiet {
        eprintln!("已重打包 {} → {}({} bytes)", args.src.display(), args.dst.display(), n);
    }
    Ok(0)
}

/// 生成 shell 补全脚本到 stdout(anyarc completions <shell>)。
pub fn write_completions(shell: clap_complete::Shell) -> anyhow::Result<()> {
    let mut cmd = <Cli as clap::CommandFactory>::command();
    let bin = cmd.get_name().to_string();
    // BrokenPipe(如 | head)不是错误:按约定忽略(与 GNU coreutils 一致);
    // 其余写错误(如 ENOSPC)经 Stdout 内部缓冲难以逐次捕获,接受忽略。
    let mut out = PipeTolerant(std::io::stdout());
    clap_complete::generate(shell, &mut cmd, bin, &mut out);
    out.0.flush().ok();
    Ok(())
}

/// 生成 man page(roff)到 stdout(anyarc man | man -l -)。
pub fn write_man() -> anyhow::Result<()> {
    let cmd = <Cli as clap::CommandFactory>::command();
    let man = clap_mangen::Man::new(cmd);
    let mut out = PipeTolerant(std::io::stdout());
    match man.render(&mut out) {
        Ok(()) => {}
        // render 内部可能仍透传 BrokenPipe(管道提前关闭),视为正常结束
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {}
        Err(e) => return Err(anyhow::anyhow!("man 生成失败: {e}")),
    }
    out.0.flush().ok();
    Ok(())
}

/// stdout 包装:吞掉 BrokenPipe(下游管道提前关闭),其余错误原样透传。
struct PipeTolerant(std::io::Stdout);

impl std::io::Write for PipeTolerant {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self.0.write(buf) {
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(buf.len()),
            r => r,
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self.0.flush() {
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
            r => r,
        }
    }
}

pub fn cmd_formats() -> anyhow::Result<u8> {    // 与 detect 的兜底/黑名单保持一致的能力表
    const ROWS: &[(&str, &str, &str)] = &[
        ("zip jar apk epub cbz xpi odt", "read", "含前置数据 zip(SFX/polyglot)、分卷 .z01、WinZip AES-99、ZipCrypto"),
        ("rar cbr", "read", "RAR4/RAR5;含密码;分卷 .rNN/.partNNN 自动聚合"),
        ("7z cb7 001", "read", "含 AES 头加密、分卷 .00N"),
        ("tar tgz taz tbz2 txz tzst tar.* cbt", "read", "全部 tar 家族"),
        ("gz bz2 xz zst Z", "read", "单流压缩"),
        ("arc arj zoo lha lzh", "read", "BBS 复古格式(arj 分卷 .aNN 支持)"),
        ("cab", "read", "MS Cabinet"),
        ("ace cba", "read", "无外部参照,变异 fuzz 通过"),
        ("adf hdf dms", "read", "Amiga 镜像"),
        ("a deb rpm cpio iso", "read", "自写容器;deb=data.tar,rpm=payload.cpio,iso=9660/Joliet"),
        ("lzma lz lz4", "read", "单流压缩(lzma-alone/lzip/LZ4 frame);tar 复合自动展开"),
        ("flac ape shn", "read", "音频只读,解码为 {stem}.wav;flac=claxon,ape=3.95+,shn=v2/v3(v0/v1 与 u-law/alaw 报错)"),
        ("tar tar.gz tgz tar.bz2 tar.xz tar.zst zip 7z gz bz2 xz zst lzma lz lz4", "create", "写路径白名单;密码仅 zip(AES-256);RAR 创建永久禁区"),
        ("freearc alz zpaq shar vhd wim udf chm bz3", "检测但不支持", "Backlog 再议;报错并给指引"),
    ];
    println!("{:<44} {:<14} 说明", "扩展名", "能力");
    for (ext, cap, note) in ROWS {
        println!("{ext:<44} {cap:<14} {note}");
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn parse_size_units() {
        assert_eq!(parse_size("0").unwrap(), 0);
        assert_eq!(parse_size("1024").unwrap(), 1024);
        assert_eq!(parse_size("300M").unwrap(), 300 << 20);
        assert_eq!(parse_size("30g").unwrap(), 30 << 30);
        assert_eq!(parse_size("2GiB").unwrap(), 2 << 30);
        assert_eq!(parse_size("512k").unwrap(), 512 << 10);
        assert_eq!(parse_size("1T").unwrap(), 1 << 40);
        assert_eq!(parse_size("100B").unwrap(), 100);
        assert!(parse_size("abc").is_err());
        assert!(parse_size("30X").is_err());
        assert!(parse_size("").is_err());
        assert!(parse_size("999999999999T").is_err()); // 溢出拒绝
    }


    #[test]
    fn auto_total_budget_rules() {
        const D: u64 = 32 << 30;
        assert_eq!(auto_total_budget(Some(0), Some(D * 10)), u64::MAX); // 显式不限
        assert_eq!(auto_total_budget(Some(6000), Some(100)), 6000); // 显式值优先(更小也生效)
        assert_eq!(auto_total_budget(Some(1 << 40), None), 1 << 40); // 显式调大
        assert_eq!(auto_total_budget(None, Some(40 << 30)), 40 << 30); // 大档案自动放大
        assert_eq!(auto_total_budget(None, Some(1024)), D); // 小档案保持默认
        assert_eq!(auto_total_budget(None, None), D); // 总长未知(流式)保持默认
    }

    use super::*;

    #[test]
    fn encoding_fix_roundtrips_only_cp437_mojibake() {
        let gbk = lookup_encoding("gbk").unwrap();
        // cp437 乱码(GBK 字节被按 cp437 解出)→ 修复为正确中文
        let gbk_bytes = gbk.encode("中文目录").0;
        let mojibake = crate::cp437::decode_bytes(&gbk_bytes);
        assert_eq!(fixed_name(&mojibake, Some(gbk)), "中文目录");
        // 已是正确 UTF-8 名(cp437 不可逆)→ 原样保留,不被 -e 破坏
        assert_eq!(fixed_name("中文目录", Some(gbk)), "中文目录");
        // ASCII 名不处理
        assert_eq!(fixed_name("plain.txt", Some(gbk)), "plain.txt");
    }

    #[test]
    fn name_match_glob_and_substring() {
        assert!(name_match("a.txt", "dir/a.txt", false)); // 无通配符 = 子串
        assert!(!name_match("A.TXT", "dir/a.txt", false));
        assert!(name_match("A.TXT", "dir/a.txt", true));
        assert!(name_match("*/a?txt", "dir/a.txt", false));
        assert!(!name_match("a?txt", "dir/a.txt", false)); // glob 不跨子串语义
        assert!(name_match("dir/*", "dir/sub/x.txt", false)); // * 可跨 /
        assert!(!name_match("zzz", "dir/a.txt", false));
    }

    /// --recursive:zip → tar.gz → tar → 叶子文件,一次性直达最内层;
    /// 中间归档移除,叶子(非归档)保留,与 test.zip 实链同构。
    #[test]
    fn recursive_extract_reaches_leaf() {
        use std::io::Write as _;
        let payload = b"inner-most-miniconda-like-sh".to_vec();

        // 1) tar(单条目 leaf.sh)
        let mut tar_bytes = Vec::new();
        {
            let mut tb = tar::Builder::new(&mut tar_bytes);
            let mut header = tar::Header::new_gnu();
            header.set_size(payload.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            tb.append_data(&mut header, "leaf.sh", &payload[..]).unwrap();
            tb.finish().unwrap();
        }
        // 2) gzip(tar) → test.tar.gz
        let mut gzb = Vec::new();
        {
            let mut e = flate2::write::GzEncoder::new(&mut gzb, flate2::Compression::default());
            e.write_all(&tar_bytes).unwrap();
            e.finish().unwrap();
        }
        // 3) zip 内含 test.tar.gz
        let dir = std::env::temp_dir().join(format!("anyarc_rec_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let outer = dir.join("outer.zip");
        {
            let mut zw = zip::ZipWriter::new(std::fs::File::create(&outer).unwrap());
            let opts: zip::write::FileOptions<'_, '_, ()> =
                zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Stored);
            zw.start_file("test.tar.gz", opts).unwrap();
            zw.write_all(&gzb).unwrap();
            zw.finish().unwrap();
        }
        // 4) 递归解压
        let out = dir.join("o");
        let args = ExtractArgs {
            common: CommonArgs {
                archives: vec![outer],
                password: None,
                overwrite: false,
                encoding: None,
                max_entry_size: None,
                max_total_size: None,
                quiet: true,
            },
            out: out.clone(),
            recursive: true,
            smart: false,
        };
        assert_eq!(cmd_extract(&args).unwrap(), 0);
        assert_eq!(std::fs::read(out.join("leaf.sh")).unwrap(), payload, "最内层叶子应直达落盘");
        assert!(!out.join("test.tar.gz").exists(), "中间归档应移除");
        assert!(!out.join("test.tar").exists(), "不应落地中间 tar");
        // 5) 非递归对照组:--no-recursive 只解一层,停在 test.tar.gz
        let out1 = dir.join("o1");
        let args1 = ExtractArgs {
            common: CommonArgs {
                archives: vec![dir.join("outer.zip")],
                password: None,
                overwrite: false,
                encoding: None,
                max_entry_size: None,
                max_total_size: None,
                quiet: true,
            },
            out: out1.clone(),
            recursive: false,
            smart: false,
        };
        assert_eq!(cmd_extract(&args1).unwrap(), 0);
        assert!(out1.join("test.tar.gz").exists() && !out1.join("leaf.sh").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// --recursive --smart:同名目录重复包裹(book/book/)自动合并成一层。
    #[test]
    fn recursive_smart_collapses_dup_dir() {
        use std::io::Write as _;
        let payload = b"final-content";
        // tar 顶层是 book/leaf.txt
        let mut tar_bytes = Vec::new();
        {
            let mut tb = tar::Builder::new(&mut tar_bytes);
            let mut h = tar::Header::new_gnu();
            h.set_size(payload.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            tb.append_data(&mut h, "book/leaf.txt", &payload[..]).unwrap();
            tb.finish().unwrap();
        }
        let mut gzb = Vec::new();
        {
            let mut e = flate2::write::GzEncoder::new(&mut gzb, flate2::Compression::default());
            e.write_all(&tar_bytes).unwrap();
            e.finish().unwrap();
        }
        // zip 里放 book/book.tar.gz(模拟网盘常见打包)
        let dir = std::env::temp_dir().join(format!("anyarc_smart_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let outer = dir.join("book.zip");
        {
            let mut zw = zip::ZipWriter::new(std::fs::File::create(&outer).unwrap());
            let opts: zip::write::FileOptions<'_, '_, ()> =
                zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Stored);
            zw.add_directory("book/", opts).unwrap();
            zw.start_file("book/book.tar.gz", opts).unwrap();
            zw.write_all(&gzb).unwrap();
            zw.finish().unwrap();
        }
        let out = dir.join("o");
        let args = ExtractArgs {
            common: CommonArgs {
                archives: vec![outer],
                password: None,
                overwrite: false,
                encoding: None,
                max_entry_size: None,
                max_total_size: None,
                quiet: true,
            },
            out: out.clone(),
            recursive: true,
            smart: true,
        };
        assert_eq!(cmd_extract(&args).unwrap(), 0);
        // 期望:o/book/leaf.txt(只有一层 book)
        assert!(out.join("book/leaf.txt").exists(), "最终 book/ 应在输出目录下");
        assert!(!out.join("book/book").exists(), "重复包裹的 book/book/ 应被合并");
        assert_eq!(std::fs::read(out.join("book/leaf.txt")).unwrap(), payload);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 分卷去重:同一卷集里多个文件同时作为参数,只解压一次。
    #[test]
    fn duplicate_volume_args_extract_once() {
        use rars::{builder::Builder, ArchiveVersion};
        let dir = std::env::temp_dir().join(format!("anyarc_voldedup_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("single.rar");
        {
            let mut b = Builder::new(ArchiveVersion::Rar50);
            b.add_bytes(b"one.txt".to_vec(), b"1".to_vec(), None, Some(0o644)).unwrap();
            b.write_to_path(&p, None).unwrap();
        }
        let out = dir.join("o");
        let args = ExtractArgs {
            common: CommonArgs {
                archives: vec![p.clone(), p.clone()],
                password: None,
                overwrite: false,
                encoding: None,
                max_entry_size: None,
                max_total_size: None,
                quiet: true,
            },
            out: out.clone(),
            recursive: false,
            smart: false,
        };
        assert_eq!(cmd_extract(&args).unwrap(), 0);
        assert_eq!(std::fs::read(out.join("one.txt")).unwrap(), b"1");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// --recursive --smart:目录内仅剩与目录同名的单条目(novel/novel 文件)时,
    /// 条目提升到压缩包同级、删除空壳目录。
    #[test]
    fn recursive_smart_lifts_single_samename() {
        use std::io::Write as _;
        let payload = b"final-payload-novel";
        // tar 根:单文件 "novel"
        let mut tar_bytes = Vec::new();
        {
            let mut tb = tar::Builder::new(&mut tar_bytes);
            let mut h = tar::Header::new_gnu();
            h.set_size(payload.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            tb.append_data(&mut h, "novel", &payload[..]).unwrap();
            tb.finish().unwrap();
        }
        let mut gzb = Vec::new();
        {
            let mut e = flate2::write::GzEncoder::new(&mut gzb, flate2::Compression::default());
            e.write_all(&tar_bytes).unwrap();
            e.finish().unwrap();
        }
        let dir = std::env::temp_dir().join(format!("anyarc_lift_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let outer = dir.join("novel.zip");
        {
            let mut zw = zip::ZipWriter::new(std::fs::File::create(&outer).unwrap());
            let opts: zip::write::FileOptions<'_, '_, ()> =
                zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Stored);
            zw.add_directory("novel/", opts).unwrap();
            zw.start_file("novel/novel.tar.gz", opts).unwrap();
            zw.write_all(&gzb).unwrap();
            zw.finish().unwrap();
        }
        // 无 smart:novel/novel 文件(中间包已删)
        let o1 = dir.join("o1");
        let args1 = ExtractArgs {
            common: CommonArgs { archives: vec![outer.clone()], password: None, overwrite: false, encoding: None, max_entry_size: None, max_total_size: None, quiet: true },
            out: o1.clone(),
            recursive: true,
            smart: false,
        };
        assert_eq!(cmd_extract(&args1).unwrap(), 0);
        assert!(o1.join("novel/novel").is_file(), "无 smart:嵌套保留");
        // 有 smart:./novel 为文件,空壳目录消失
        let o2 = dir.join("o2");
        let args2 = ExtractArgs {
            common: CommonArgs { archives: vec![outer], password: None, overwrite: false, encoding: None, max_entry_size: None, max_total_size: None, quiet: true },
            out: o2.clone(),
            recursive: true,
            smart: true,
        };
        assert_eq!(cmd_extract(&args2).unwrap(), 0);
        assert!(o2.join("novel").is_file(), "smart:条目应提升到同级");
        assert_eq!(std::fs::read(o2.join("novel")).unwrap(), payload);
        assert!(!o2.join("novel/novel").exists(), "空壳目录应被删除");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Info-ZIP 风格分卷 zip:.z01+.zip 虚拟串联解压(内容+权限)
    #[test]
    fn spanned_zip_extract() {
        use std::io::Cursor;
        // 1) 原始单文件 zip(stored,2 条)
        let mut orig: Vec<u8> = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(Cursor::new(&mut orig));
            let o1: zip::write::FileOptions<'_, '_, ()> =
                zip::write::FileOptions::default().unix_permissions(0o755);
            zw.start_file("dir/run.sh", o1).unwrap();
            std::io::Write::write_all(&mut zw, b"#!/bin/sh\nhi\n").unwrap();
            let o2: zip::write::FileOptions<'_, '_, ()> = zip::write::FileOptions::default();
            zw.start_file("dir/blob.bin", o2).unwrap();
            std::io::Write::write_all(&mut zw, &vec![0x42u8; 4096]).unwrap();
            zw.finish().unwrap();
        }
        // 2) 找 EOCD → cd_off/cd_size → 在 CD 中部切一刀(z01 含 CD 前半)
        let eocd_pos = (0..orig.len().saturating_sub(21)).rev().find(|i| &orig[*i..*i + 4] == b"PK\x05\x06").unwrap();
        let cd_size = u32::from_le_bytes(orig[eocd_pos + 12..eocd_pos + 16].try_into().unwrap()) as usize;
        let cd_off = u32::from_le_bytes(orig[eocd_pos + 16..eocd_pos + 20].try_into().unwrap()) as usize;
        let cut = cd_off + cd_size / 2;
        let mut last = orig[cut..].to_vec();
        // 模拟分卷元数据:末卷 EOCD this-disk=1(CD 起始盘保持 0,zip -s 行为)
        let eo_in_last = last.len() - 22;
        last[eo_in_last + 4..eo_in_last + 6].copy_from_slice(&1u16.to_le_bytes());
        let dir = std::env::temp_dir().join(format!("anyarc_spanzip_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("x.z01"), &orig[..cut]).unwrap();
        std::fs::write(dir.join("x.zip"), &last).unwrap();
        // 3) extract(传末卷;传 z01 也应同样工作,第二断言)
        for entry in ["x.zip", "x.z01"] {
            let out = dir.join(format!("o_{}", entry.replace('.', "_")));
            let args = ExtractArgs {
                common: CommonArgs {
                    archives: vec![dir.join(entry)],
                    password: None,
                    overwrite: false,
                    encoding: None,
                    max_entry_size: None,
                    max_total_size: None,
                    quiet: true,
                },
                out: out.clone(),
                recursive: false,
                smart: false,
            };
            assert_eq!(cmd_extract(&args).unwrap(), 0, "entry={entry}");
            assert_eq!(std::fs::read(out.join("dir/run.sh")).unwrap(), b"#!/bin/sh\nhi\n", "entry={entry}");
            assert_eq!(std::fs::read(out.join("dir/blob.bin")).unwrap().len(), 4096, "entry={entry}");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let md = std::fs::metadata(out.join("dir/run.sh")).unwrap().permissions();
                assert_eq!(md.mode() & 0o777, 0o755, "分卷 zip 权限还原 entry={entry}");
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
