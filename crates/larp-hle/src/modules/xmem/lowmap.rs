//! What takes the addresses below 4 GiB, for the log when the title's 32-bit
//! graphics heap finds no room there. Sizes, kinds and the file names of
//! loaded images only: never a folder, never what is in the memory.

use std::ffi::c_void;

use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_FREE, MEM_IMAGE, MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery,
};
use windows_sys::Win32::System::ProcessStatus::K32GetMappedFileNameW;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessMitigationPolicy, ProcessASLRPolicy,
};

const MIB: usize = 1 << 20;
/// The host places reservations on these boundaries only.
const GRANULARITY: usize = 64 << 10;
const END: usize = 1 << 32;
/// How many blocks are named, the biggest first.
const NAMED: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Image,
    Mapped,
    Private,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Image => "image",
            Kind::Mapped => "mapped",
            Kind::Private => "private",
        }
    }
}

/// One allocation, as far as it lies below 4 GiB.
#[derive(Debug, PartialEq, Eq)]
struct Block {
    base: usize,
    size: usize,
    committed: usize,
    kind: Kind,
    /// An image's file name, without its folder.
    file: Option<String>,
}

/// The process's random placement of memory, from Windows Exploit protection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Aslr {
    bottom_up: bool,
    high_entropy: bool,
}

/// The addresses below 4 GiB at one moment.
#[derive(Debug)]
pub(super) struct LowMap {
    /// The biggest first.
    blocks: Vec<Block>,
    /// The biggest range a reservation could take.
    gap: usize,
    aslr: Option<Aslr>,
}

impl LowMap {
    pub(super) fn take() -> Self {
        let mut map = Self::collect(query);
        for block in map.blocks.iter_mut().take(NAMED) {
            if block.kind == Kind::Image {
                block.file = image_file(block.base);
            }
        }
        map.aslr = aslr();
        map
    }

    /// Walks the regions `query` gives for an address, up to 4 GiB.
    fn collect(query: impl Fn(usize) -> Option<MEMORY_BASIC_INFORMATION>) -> Self {
        let mut blocks: Vec<Block> = Vec::new();
        let mut gap = 0;
        // The first 64 KiB are never given out.
        let mut at = GRANULARITY;
        while at < END {
            let Some(region) = query(at) else { break };
            let end = (region.BaseAddress as usize).saturating_add(region.RegionSize).min(END);
            if end <= at {
                break;
            }
            if region.State == MEM_FREE {
                gap = gap.max(end.saturating_sub(at.next_multiple_of(GRANULARITY)));
            } else {
                let base = region.AllocationBase as usize;
                let committed = if region.State == MEM_COMMIT { end - at } else { 0 };
                match blocks.last_mut() {
                    Some(block) if block.base == base => {
                        block.size += end - at;
                        block.committed += committed;
                    }
                    _ => blocks.push(Block {
                        base,
                        size: end - at,
                        committed,
                        kind: match region.Type {
                            MEM_IMAGE => Kind::Image,
                            MEM_MAPPED => Kind::Mapped,
                            _ => Kind::Private,
                        },
                        file: None,
                    }),
                }
            }
            at = end;
        }
        blocks.sort_by_key(|block| std::cmp::Reverse(block.size));
        Self { blocks, gap, aslr: None }
    }

    /// The log's lines, without their subject.
    pub(super) fn lines(&self) -> Vec<String> {
        let sum = |kind: Option<Kind>| {
            let sizes = self.blocks.iter().filter(|b| kind.is_none_or(|k| b.kind == k)).map(|b| b.size);
            mb(sizes.sum())
        };
        let mut lines = vec![
            format!(
                "memory below 4 GB: {} used by {} blocks (image {}, mapped {}, private {}), biggest free gap {}",
                sum(None),
                self.blocks.len(),
                sum(Some(Kind::Image)),
                sum(Some(Kind::Mapped)),
                sum(Some(Kind::Private)),
                mb(self.gap),
            ),
            match self.aslr {
                Some(aslr) => format!(
                    "  for this process: Bottom-up ASLR {}, High-entropy ASLR {}",
                    on(aslr.bottom_up),
                    on(aslr.high_entropy)
                ),
                None => "  for this process: Bottom-up and High-entropy ASLR could not be read".to_owned(),
            },
        ];
        lines.extend(self.blocks.iter().take(NAMED).map(|block| {
            let file = block.file.as_deref().map(|name| format!(" {name}")).unwrap_or_default();
            format!(
                "  {} {}{file} at {:#x}, {} committed",
                mb(block.size),
                block.kind.name(),
                block.base,
                mb(block.committed)
            )
        }));
        lines
    }

    pub(super) fn log(&self) {
        for line in self.lines() {
            tracing::warn!("xmem: {line}");
        }
    }
}

fn mb(bytes: usize) -> String {
    format!("{:.1} MB", bytes as f64 / MIB as f64)
}

fn on(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

fn query(at: usize) -> Option<MEMORY_BASIC_INFORMATION> {
    // SAFETY: MEMORY_BASIC_INFORMATION is plain data.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: asks about the process's own address space, into `info`.
    let known = unsafe { VirtualQuery(at as *const c_void, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
    (known != 0).then_some(info)
}

/// The file name of the image mapped at `base`.
fn image_file(base: usize) -> Option<String> {
    let mut path = [0u16; 1024];
    // SAFETY: the buffer's length is passed. Reads the system's record of the
    // mapping and takes no loader lock.
    let len = unsafe {
        K32GetMappedFileNameW(GetCurrentProcess(), base as *const c_void, path.as_mut_ptr(), path.len() as u32)
    };
    file_name(&String::from_utf16_lossy(&path[..len as usize]))
}

/// The last part of a path. A control character must not break the log's line.
fn file_name(path: &str) -> Option<String> {
    let name = path.rsplit(['\\', '/']).next()?;
    let name: String = name.chars().filter(|c| !c.is_control()).take(80).collect();
    (!name.is_empty()).then_some(name)
}

fn aslr() -> Option<Aslr> {
    // PROCESS_MITIGATION_ASLR_POLICY: one word of flags, bottom-up
    // randomization at bit 0 and high entropy at bit 2.
    let mut flags = 0u32;
    // SAFETY: the policy's size is passed with room for it.
    let known = unsafe {
        GetProcessMitigationPolicy(GetCurrentProcess(), ProcessASLRPolicy, (&raw mut flags).cast(), size_of::<u32>())
    };
    (known != 0).then_some(Aslr { bottom_up: flags & 1 != 0, high_entropy: flags & 4 != 0 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{MEM_PRIVATE, MEM_RESERVE};

    fn region(base: usize, size: usize, allocation: usize, state: u32, kind: u32) -> MEMORY_BASIC_INFORMATION {
        // SAFETY: plain data.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        info.BaseAddress = base as *mut c_void;
        info.RegionSize = size;
        info.AllocationBase = allocation as *mut c_void;
        info.State = state;
        info.Type = kind;
        info
    }

    fn map(regions: &[MEMORY_BASIC_INFORMATION]) -> LowMap {
        LowMap::collect(|at| {
            regions.iter().copied().find(|r| (r.BaseAddress as usize..r.BaseAddress as usize + r.RegionSize).contains(&at))
        })
    }

    #[test]
    fn blocks_are_whole_allocations_biggest_first_and_end_at_4_gib() {
        let a = 0x1000_0000;
        let b = 0x8000_0000;
        let low = map(&[
            region(0, a, 0, MEM_FREE, 0),
            // One image: headers and code committed, a part reserved.
            region(a, MIB, a, MEM_COMMIT, MEM_IMAGE),
            region(a + MIB, 3 * MIB, a, MEM_RESERVE, MEM_IMAGE),
            region(a + 4 * MIB, b - a - 4 * MIB, 0, MEM_FREE, 0),
            region(b, MIB, b, MEM_COMMIT, MEM_MAPPED),
            region(b + MIB, END - b - 2 * MIB, 0, MEM_FREE, 0),
            // Goes on above 4 GiB: only what lies below counts.
            region(END - MIB, 64 * MIB, END - MIB, MEM_RESERVE, MEM_PRIVATE),
        ]);
        let blocks: Vec<_> = low.blocks.iter().map(|b| (b.base, b.size, b.committed, b.kind)).collect();
        assert_eq!(
            blocks,
            [
                (a, 4 * MIB, MIB, Kind::Image),
                (b, MIB, MIB, Kind::Mapped),
                (END - MIB, MIB, 0, Kind::Private)
            ]
        );
        assert_eq!(low.gap, END - b - 2 * MIB);
    }

    #[test]
    fn a_gap_counts_from_where_a_reservation_could_start() {
        let a = 0x10_0000;
        let low = map(&[
            region(GRANULARITY, a - GRANULARITY, GRANULARITY, MEM_COMMIT, MEM_PRIVATE),
            region(a, 0x3000, a, MEM_COMMIT, MEM_PRIVATE),
            region(a + 0x3000, 0x2d000, 0, MEM_FREE, 0),
            region(a + 0x30000, END - a - 0x30000, a + 0x30000, MEM_RESERVE, MEM_PRIVATE),
        ]);
        assert_eq!(low.gap, 0x20000);
        // Less than one step of it is no gap at all.
        assert_eq!(map(&[region(GRANULARITY + 0x1000, 0x2000, 0, MEM_FREE, 0)]).gap, 0);
    }

    #[test]
    fn the_lines_name_files_without_folders() {
        assert_eq!(file_name(r"\Device\HarddiskVolume3\Users\someone\mods\Menu.asi").as_deref(), Some("Menu.asi"));
        assert_eq!(file_name("a/b\r\n.dll").as_deref(), Some("b.dll"));
        assert_eq!(file_name(r"C:\folder\"), None);
        assert_eq!(file_name(""), None);

        let block = |size, kind, file: Option<&str>| Block {
            base: 0x1000_0000,
            size,
            committed: MIB / 2,
            kind,
            file: file.map(str::to_owned),
        };
        let mut low = LowMap {
            blocks: vec![block(300 * MIB, Kind::Private, None), block(4 * MIB, Kind::Image, Some("Menu.asi"))],
            gap: 120 * MIB,
            aslr: Some(Aslr { bottom_up: true, high_entropy: false }),
        };
        assert_eq!(
            low.lines(),
            [
                "memory below 4 GB: 304.0 MB used by 2 blocks (image 4.0 MB, mapped 0.0 MB, private 300.0 MB), biggest free gap 120.0 MB",
                "  for this process: Bottom-up ASLR on, High-entropy ASLR off",
                "  300.0 MB private at 0x10000000, 0.5 MB committed",
                "  4.0 MB image Menu.asi at 0x10000000, 0.5 MB committed",
            ]
        );
        low.aslr = None;
        assert!(low.lines()[1].contains("could not be read"));
        low.blocks = (0..40).map(|_| block(MIB, Kind::Private, None)).collect();
        assert_eq!(low.lines().len(), 2 + NAMED);
    }

    #[test]
    fn this_process_can_be_read() {
        let low = LowMap::take();
        assert!(low.gap <= END);
        assert!(low.aslr.is_some());
        // Every process has the system's shared page below 2 GiB.
        assert!(!low.blocks.is_empty());
        assert!(low.lines().iter().all(|line| !line.contains(['\\', '/']) && line.len() <= 200), "{:?}", low.lines());
        assert_eq!(image_file(query(query as *const () as usize).unwrap().AllocationBase as usize).as_deref(),
            std::env::current_exe().unwrap().file_name().unwrap().to_str());
    }
}
