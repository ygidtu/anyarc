//! 统一后端抽象。
//!
//! `unarc-rs` 的 `UnifiedArchive<T>` 以 `T` 单态化(普通文件 / 分卷 Reader 类型不同),
//! 这里用 trait object 抹平,同时:
//! - 定义与任何库解耦的 `Entry`/`Format`(自写容器与 unarc 共用一套接口);
//! - 吸收 unarc 实测坑:目录/不读的条目必须显式 skip,否则 tar 类后端死循环;
//! - ACE/CAB 内部 `\` 分隔符 → 统一归一化为 `/`。

pub mod rar;
pub mod unarc;
pub mod zipspan;

use std::path::{Path, PathBuf};

use unarc_rs::unified::ArchiveFormat;

/// 归档格式(unarc 支持的直接内嵌其枚举;自写容器单列)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Unarc(ArchiveFormat),
    /// ar 归档(`!<arch>`,含 Unix .a)
    Ar,
    /// Debian 包(ar 容器,只暴露 data.tar)
    Deb,
    /// RPM 包(暴露解压后的 payload 为单条 .cpio)
    Rpm,
    /// cpio(newc ASCII)
    Cpio,
    /// ISO 9660
    Iso,
    /// LZMA-alone 单流
    LzmaAlone,
    /// lzip 容器
    Lzip,
    /// LZ4 frame
    Lz4,
    /// gzip 单流(自写 MultiGzDecoder,多成员拼接)
    Gz,
    /// FLAC(解码为 WAV)
    Flac,
    /// Monkey's Audio(解码为 WAV)
    Ape,
    /// Shorten(解码为 WAV)
    Shn,
}

impl Format {
    pub fn name(&self) -> String {
        match self {
            Format::Unarc(f) => f.name().to_string(),
            Format::Ar => "ar".into(),
            Format::Deb => "deb".into(),
            Format::Rpm => "rpm".into(),
            Format::Cpio => "cpio".into(),
            Format::Iso => "iso".into(),
            Format::LzmaAlone => "lzma".into(),
            Format::Lzip => "lzip".into(),
            Format::Gz => "GZip".into(),
            Format::Lz4 => "lz4".into(),
            Format::Flac => "FLAC".into(),
            Format::Ape => "APE".into(),
            Format::Shn => "Shorten".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Directory,
    Symlink,
    HardLink,
    Special,
}

/// 与库解耦的条目快照;后端在 `next_entry` 时构造。
#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String, // 已归一化分隔符(\ → /)
    pub kind: EntryKind,
    pub size: u64,
    pub compressed_size: u64,
    pub method: String,
    pub mtime_epoch: Option<u64>,
    pub encrypted: bool,
    pub link_target: Option<String>,
    /// unix 权限位(0o7777 低 12 位);None = 归档格式不提供(保持 umask 默认)
    pub mode: Option<u32>,
}

/// 打开归档的选项(限额、密码、CRC 校验)。
#[derive(Debug, Clone)]
pub struct OpenOptions {
    pub password: Option<String>,
    pub verify_crc: bool,
    /// 单条目解压后上限(字节),None = 不限
    pub max_entry_size: Option<u64>,
    /// 整档解压总量上限
    pub max_total_size: Option<u64>,
    /// 单流压缩格式(gz/bz2/…)解压出的目标文件名
    pub single_file_name: Option<String>,
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self {
            password: None,
            verify_crc: true,
            max_entry_size: Some(4 << 30), // 4 GiB(整读进内存路径的内存防线)
            // 写盘总量防线在 CLI 顶层(cli::auto_total_budget,可按声明总量自动放大),
            // 后端不再自行按"剩余预算"拒绝;个别后端(rar 流式)尊重传入值,默认不限
            max_total_size: None,
            single_file_name: None,
        }
    }
}

/// 流式写入的分块大小(进度条按块推进,避免一次性跳变)。
pub const WRITE_CHUNK: usize = 256 * 1024;

/// 已打开归档的统一迭代接口。
/// 条目以"游标"语义操作:`read_current`/`skip_current` 作用于最近一次
/// `next_entry` 返回的条目(顺序流后端无法回读,故不提供按条目操作)。
pub trait ArchiveBackend {
    /// 实际检测出的格式(可能与请求不同,如分卷聚合)。
    fn format(&self) -> Format;
    /// 取下一个条目;读或 skip 后才前进。
    fn next_entry(&mut self) -> anyhow::Result<Option<Entry>>;
    /// 整条目读入内存(M1 条目大小受限额约束;solid 归档顺序读)。读后条目已消费。
    fn read_current(&mut self) -> anyhow::Result<Vec<u8>>;
    /// 跳过当前条目(目录/`--json` 列表模式用)。
    fn skip_current(&mut self) -> anyhow::Result<()>;
    /// 单文件作业(单流压缩,解压产物恰为一个文件):extract 用 pv 风格进度条。
    fn is_single_file(&self) -> bool {
        false
    }
    /// 条目是否自带 unix mode(自写容器 true;unarc 后端 false → extract 走
    /// header 边信道补 mode,对复合流(tgz 等)意味着一次额外解压扫描)。
    fn provides_mode(&self) -> bool {
        false
    }
    /// 归档解压后总字节数(可在不解压的情况下枚举条目时提供):
    /// extract 进度条据此显示 进度条/百分比/ETA;None = 未知(spinner 模式)。
    fn total_uncompressed(&self) -> Option<u64> {
        None
    }
    /// 打开本归档实际消费的文件路径(分卷后端返回全部卷):
    /// CLI 对重复参数去重,避免同一卷集被解压多次。
    fn consumed_paths(&self) -> Vec<PathBuf> {
        Vec::new()
    }
    /// 流式把当前条目解压数据写入 w,返回写入字节数。
    /// 可流式的后端应覆盖(边解压边推进度);默认整读后分块写。
    fn read_current_to(&mut self, w: &mut dyn std::io::Write) -> anyhow::Result<u64> {
        let data = self.read_current()?;
        let mut off = 0usize;
        while off < data.len() {
            let end = (off + WRITE_CHUNK).min(data.len());
            w.write_all(&data[off..end])?;
            off = end;
        }
        Ok(data.len() as u64)
    }
}

/// 打开一个已探测过的归档,返回后端实例。分卷(7z .001 / zip .z01)在此聚合。
pub fn open(path: &Path, det: &crate::detect::Detected, opts: &OpenOptions) -> anyhow::Result<Box<dyn ArchiveBackend>> {
    match det.kind {
        crate::detect::Known::Unarc(_) => unarc::open(path, det, opts),
        crate::detect::Known::Container(_) => crate::container::open(path, det, opts),
        crate::detect::Known::Backlog(_) => unarc::open(path, det, opts), // 由 unarc::open 统一报错
    }
}
