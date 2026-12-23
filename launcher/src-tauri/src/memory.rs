//! Installed memory modules and their channel layout.
//!
//! On Windows the modules come from SMBIOS Type 17. Firmware names slots in
//! different ways, so a channel is inferred from the locator strings only when
//! they carry one ("P0 CHANNEL A", "DIMM_A1", "Controller1-ChannelA-DIMM0").
//! Anything else stays unknown: this information is advisory and must not warn
//! on a guess.

use std::sync::OnceLock;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MemoryModule {
    pub locator: String,
    pub bank: String,
    pub capacity_bytes: u64,
    pub speed_mts: u32,
    pub memory_type: u8,
    pub form_factor: u8,
    pub array_handle: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChannelLayout {
    Unknown,
    Single,
    SameChannel(char),
    Multi { modules: usize, channels: usize },
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Channel {
    cpu: Option<u16>,
    controller: Option<u16>,
    name: char,
}

struct Position {
    channel: Channel,
    slot: u16,
    // Bare A1/A2 and numeric bank IDs are not enough to advise moving RAM.
    bare: bool,
    explicit: bool,
    bank_id: Option<u16>,
}

fn agree<T: Eq>(left: Option<T>, right: Option<T>) -> Option<Option<T>> {
    match (left, right) {
        (Some(a), Some(b)) if a != b => None,
        (a, b) => Some(a.or(b)),
    }
}

/// Match whole fields. A substring match could silently drop an unfamiliar
/// controller prefix or turn "Channel10" into "Channel1".
fn position(module: &MemoryModule) -> Option<Position> {
    use regex::Regex;
    static FIELD: OnceLock<Regex> = OnceLock::new();
    let field = FIELD.get_or_init(|| {
        Regex::new(concat!(
            r"(?i-u)^",
            r"(?:(?:cpu|p)[ _-]*(?P<cpu>0|[1-9][0-9]*)[ _-]+)?",
            r"(?:controller[ _-]*(?P<mc>0|[1-9][0-9]*)[ _-]+)?",
            r"(?:(?:channel|ch)[ _-]*(?P<ch>[a-d0-9])(?:[ _-]+|$))?",
            r"(?:(?P<dimm>dimm)[ _-]*)?",
            r"(?:(?P<letter>[a-d])?(?P<slot>[0-9]))?$",
        ))
        .expect("valid SMBIOS locator")
    });
    static BANK: OnceLock<Regex> = OnceLock::new();
    let bank = BANK.get_or_init(|| Regex::new(r"(?i-u)^bank[ _-]*(0|[1-9][0-9]*)$").unwrap());

    let mut cpu = None;
    let mut controller = None;
    let mut name = None;
    let mut slot = None;
    let mut bare = false;
    let mut has_channel_label = false;
    let mut bank_id = None;
    for (is_bank, text) in [(false, module.locator.trim()), (true, module.bank.trim())] {
        if text.is_empty() {
            continue;
        }
        if is_bank && let Some(id) = bank.captures(text) {
            bank_id = Some(id[1].parse().ok()?);
            continue;
        }
        let caps = field.captures(text)?;
        let number = |key: &str| {
            caps.name(key)
                .map(|s| s.as_str().parse::<u16>())
                .transpose()
                .ok()
        };
        let letter = |key: &str| {
            caps.name(key)
                .map(|s| s.as_str().as_bytes()[0].to_ascii_uppercase() as char)
        };
        let explicit = letter("ch");
        has_channel_label |= explicit.is_some();
        let short = letter("letter");
        let index = number("slot")?;
        let dimm = caps.name("dimm").is_some();
        if !dimm && index.is_some() {
            // Reject unlabeled numbers and malformed suffixes such as "Channel A 2".
            if short.is_none() || text.len() != 2 {
                return None;
            }
            bare = true;
        } else if index.is_none() && (dimm || explicit.is_none()) {
            return None;
        }
        cpu = agree(cpu, number("cpu")?)?;
        controller = agree(controller, number("mc")?)?;
        name = agree(name, agree(explicit, short)?)?;
        slot = agree(slot, index)?;
    }
    Some(Position {
        channel: Channel {
            cpu,
            controller,
            name: name?,
        },
        slot: slot?,
        bare,
        explicit: has_channel_label,
        bank_id,
    })
}

pub(crate) fn layout(modules: &[MemoryModule]) -> ChannelLayout {
    use ChannelLayout::*;
    let Some(first) = modules.first() else {
        return Unknown;
    };
    // Only advise on socketed DIMM/SODIMM and ordinary DDR. A soldered
    // LPDDR package may expose several channels as a single device.
    if modules.iter().any(|m| {
        !matches!(m.form_factor, 0x09 | 0x0d)
            || !matches!(m.memory_type, 0x12 | 0x13 | 0x18 | 0x1a | 0x22)
            || m.form_factor != first.form_factor
            || m.memory_type != first.memory_type
            || m.array_handle != first.array_handle
    }) {
        return Unknown;
    }
    let Some(mut positions) = modules.iter().map(position).collect::<Option<Vec<_>>>() else {
        return Unknown;
    };
    let reference = &positions[0];
    let key = &reference.channel;
    if positions.iter().any(|p| {
        p.channel.cpu.is_some() != key.cpu.is_some()
            || p.channel.controller.is_some() != key.controller.is_some()
            || p.channel.name.is_ascii_digit() != key.name.is_ascii_digit()
            || p.bare != reference.bare
            || p.explicit != reference.explicit
            || p.bank_id.is_some() != reference.bank_id.is_some()
    }) {
        return Unknown;
    }
    if modules.len() == 1 {
        return if reference.bare { Unknown } else { Single };
    }
    // Slot numbers are local to a channel. Duplicate positions or different
    // bank IDs on a purportedly shared channel leave the wiring ambiguous.
    positions.sort_unstable_by(|a, b| (&a.channel, a.slot).cmp(&(&b.channel, b.slot)));
    if positions.windows(2).any(|pair| {
        pair[0].channel == pair[1].channel
            && (pair[0].slot == pair[1].slot || pair[0].bank_id != pair[1].bank_id)
    }) {
        return Unknown;
    }
    positions.dedup_by(|a, b| a.channel == b.channel);
    match positions.as_slice() {
        [p] if p.bare => Unknown,
        [p] => SameChannel(p.channel.name),
        _ => Multi {
            modules: modules.len(),
            channels: positions.len(),
        },
    }
}

/// Wording for diagnostics: "2 channels populated", and so on.
pub(crate) fn layout_label(layout: &ChannelLayout) -> String {
    match layout {
        ChannelLayout::Unknown => "channel layout not reported".into(),
        ChannelLayout::Single => "1 socketed module detected".into(),
        ChannelLayout::SameChannel(channel) => {
            format!("all modules on channel {channel}")
        }
        ChannelLayout::Multi { channels, .. } => format!("{channels} channels populated"),
    }
}

pub(crate) fn memory_type_name(code: u8) -> &'static str {
    match code {
        0x12 => "DDR",
        0x13 => "DDR2",
        0x18 => "DDR3",
        0x1a => "DDR4",
        0x1b => "LPDDR",
        0x1c => "LPDDR2",
        0x1d => "LPDDR3",
        0x1e => "LPDDR4",
        0x20 => "HBM",
        0x21 => "HBM2",
        0x22 => "DDR5",
        0x23 => "LPDDR5",
        0x24 => "HBM3",
        0x25 => "HBM3E",
        _ => "unknown",
    }
}

#[cfg(windows)]
pub(crate) fn detect() -> &'static [MemoryModule] {
    static MODULES: OnceLock<Vec<MemoryModule>> = OnceLock::new();
    MODULES.get_or_init(read_firmware)
}

#[cfg(windows)]
fn read_firmware() -> Vec<MemoryModule> {
    use windows::Win32::System::SystemInformation::{GetSystemFirmwareTable, RSMB};

    // SAFETY: the size query passes no buffer; the second call writes into a
    // buffer of exactly the size the first call returned.
    let size = unsafe { GetSystemFirmwareTable(RSMB, 0, None) };
    if size == 0 {
        return Vec::new();
    }
    let mut table = vec![0u8; size as usize];
    let written = unsafe { GetSystemFirmwareTable(RSMB, 0, Some(table.as_mut_slice())) };
    if written == 0 || written as usize > table.len() {
        return Vec::new();
    }
    table.truncate(written as usize);
    parse_smbios(&table)
}

/// Reject a partial inventory. Dropping an unreadable populated slot could
/// turn a healthy pair into a single-module advisory.
#[cfg(any(windows, test))]
fn parse_smbios(table: &[u8]) -> Vec<MemoryModule> {
    parse_inventory(table).unwrap_or_default()
}

#[cfg(any(windows, test))]
fn parse_inventory(table: &[u8]) -> Option<Vec<MemoryModule>> {
    let len = u32::from_le_bytes(table.get(4..8)?.try_into().ok()?) as usize;
    let mut data = table.get(8..)?.get(..len)?;
    let mut modules = Vec::new();
    while !data.is_empty() {
        let len = usize::from(*data.get(1)?);
        if len < 4 {
            return None;
        }
        let formatted = data.get(..len)?;
        let rest = &data[len..];
        let end = rest.windows(2).position(|pair| pair == [0, 0])?;
        let strings = &rest[..end];
        data = &rest[end + 2..];
        match formatted[0] {
            127 => break,
            17 => {
                let size = u16::from_le_bytes(formatted.get(0x0c..0x0e)?.try_into().ok()?);
                if size != 0 {
                    modules.push(memory_module(formatted, strings, size)?);
                }
            }
            _ => {}
        }
    }
    Some(modules)
}

#[cfg(any(windows, test))]
fn memory_module(record: &[u8], strings: &[u8], size: u16) -> Option<MemoryModule> {
    let capacity_bytes = match size {
        0xffff => return None, // unknown size, not an empty slot
        0x7fff => {
            let mb = u32::from_le_bytes(record.get(0x1c..0x20)?.try_into().ok()?);
            u64::from(mb & 0x7fff_ffff) << 20
        }
        kib if kib & 0x8000 != 0 => u64::from(kib & 0x7fff) << 10,
        mb => u64::from(mb) << 20,
    };
    if capacity_bytes == 0 {
        return None;
    }
    let string = |index: u8| {
        if index == 0 {
            return Some(String::new());
        }
        if strings.is_empty() {
            return None;
        }
        let value = strings.split(|&b| b == 0).nth(usize::from(index - 1))?;
        let value = String::from_utf8_lossy(value);
        (!value.trim().is_empty()).then(|| value.trim().to_owned())
    };
    let speed = |offset| {
        let value = u16::from_le_bytes(record.get(offset..offset + 2)?.try_into().ok()?);
        (!matches!(value, 0 | 0xffff)).then_some(u32::from(value))
    };
    Some(MemoryModule {
        memory_type: *record.get(0x12)?,
        array_handle: u16::from_le_bytes([record[4], record[5]]),
        form_factor: record[0x0e],
        locator: string(record[0x10])?,
        bank: string(record[0x11])?,
        capacity_bytes,
        speed_mts: speed(0x20).or_else(|| speed(0x15)).unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(locator: &str, bank: &str) -> MemoryModule {
        MemoryModule {
            locator: locator.into(),
            bank: bank.into(),
            capacity_bytes: 8 << 30,
            memory_type: 0x1a,
            form_factor: 0x09,
            ..Default::default()
        }
    }

    fn dual(a: MemoryModule, b: MemoryModule) {
        assert_eq!(
            layout(&[a, b]),
            ChannelLayout::Multi {
                modules: 2,
                channels: 2
            }
        );
    }

    #[test]
    fn intel_controller_and_cpu_are_part_of_the_channel() {
        dual(
            module("Controller0-ChannelA-DIMM1", "BANK 0"),
            module("Controller1-ChannelA-DIMM1", "BANK 2"),
        );
        dual(
            module("CPU0_Controller0_ChannelA_DIMM0", ""),
            module("CPU1_Controller0_ChannelA_DIMM1", ""),
        );
        dual(
            module("DIMM 0", "P0 CHANNEL A"),
            module("DIMM 1", "P1 CHANNEL A"),
        );
        dual(
            module("Controller0-ChannelA-DIMM0", "P0 CHANNEL A"),
            module("Controller1-ChannelA-DIMM1", "P0 CHANNEL A"),
        );
    }

    #[test]
    fn amd_and_common_two_and_four_slot_layouts() {
        dual(
            module("DIMM 1", "P0 CHANNEL A"),
            module("DIMM 1", "P0 CHANNEL B"),
        );
        dual(module("DIMM 0", "CH0"), module("DIMM 0", "CH1"));
        dual(module("A1", ""), module("B1", ""));
        dual(module("ChannelA-DIMM0", ""), module("ChannelB-DIMM0", ""));
        for (slots, channels) in [
            (["DIMM_A1", "DIMM_A2", "DIMM_B1", "DIMM_B2"], 2),
            (["DIMMA1", "DIMMB1", "DIMMC1", "DIMMD1"], 4),
        ] {
            assert_eq!(
                layout(&slots.map(|s| module(s, ""))),
                ChannelLayout::Multi {
                    modules: 4,
                    channels
                }
            );
        }
    }

    #[test]
    fn two_distinct_slots_on_one_identified_channel() {
        for pair in [
            [module("DIMM_A1", "BANK 0"), module("DIMM_A2", "BANK 0")],
            [
                module("DIMM 0", "P0 CHANNEL A"),
                module("DIMM 1", "p0 channel a"),
            ],
            [
                module("Controller0-ChannelA-DIMM0", ""),
                module("Controller0-ChannelA-DIMM1", ""),
            ],
        ] {
            assert_eq!(layout(&pair), ChannelLayout::SameChannel('A'));
        }
    }

    #[test]
    fn one_socketed_module_only_with_known_placement() {
        assert_eq!(layout(&[]), ChannelLayout::Unknown);
        for factor in [0x09, 0x0d] {
            let mut m = module("DIMM 0", "P0 CHANNEL A");
            m.form_factor = factor;
            assert_eq!(layout(&[m]), ChannelLayout::Single);
        }
        for (factor, kind) in [(0, 0x1a), (2, 0x22), (0x0b, 0x23), (0x0d, 0x1e), (9, 0)] {
            let mut m = module("DIMM_A1", "");
            m.form_factor = factor;
            m.memory_type = kind;
            assert_eq!(layout(std::slice::from_ref(&m)), ChannelLayout::Unknown);
            assert_eq!(layout(&[m, module("DIMM_A2", "")]), ChannelLayout::Unknown);
        }
        for (locator, bank) in [
            ("", ""),
            ("DIMM 0", "BANK 0"),
            ("A1", ""),
            ("DIMM_A1", "CHANNEL B"),
        ] {
            assert_eq!(layout(&[module(locator, bank)]), ChannelLayout::Unknown);
        }
    }

    #[test]
    fn incompatible_scopes_duplicates_and_opaque_wmi_style_names_are_unknown() {
        for (a, b) in [
            (("Controller0-ChannelA-DIMM0", ""), ("ChannelA-DIMM1", "")),
            (("CPU0-ChannelA-DIMM0", ""), ("ChannelA-DIMM1", "")),
            (("DIMM_A1", "P0 CHANNEL A"), ("DIMM_A2", "CHANNEL A")),
            (("DIMM_A1", "CHANNEL B"), ("DIMM_A2", "CHANNEL A")),
            (
                ("CPU0-ChannelA-DIMM0", "P1 CHANNEL A"),
                ("CPU0-ChannelA-DIMM1", "P1 CHANNEL A"),
            ),
            (
                ("Controller0-ChannelA-DIMM0", "Controller1-ChannelA"),
                ("Controller0-ChannelA-DIMM1", "Controller1-ChannelA"),
            ),
            (("DIMM_A1", "BANK 0"), ("DIMM_A2", "BANK 1")),
            (("DIMM_A1", ""), ("ChannelA-DIMM2", "")),
            (("DIMM_A1", ""), ("DIMM_A2", "BANK 0")),
            (("DIMM 0", "P0 CHANNEL A"), ("DIMM 0", "P0 CHANNEL A")),
            (("DIMM_A1", ""), ("DIMM_A2", "Controller1-ChannelA")),
            (("DIMM_A1", ""), ("DIMM_A1", "")),
            (("DIMM_A1", ""), ("DIMM 1", "BANK 1")),
            (("A1", ""), ("A2", "")),
            (("DIMM 0", "Channel10"), ("DIMM 1", "Channel11")),
            (("DIMM 0", "ChannelA"), ("DIMM 1", "Channel0")),
            (("DIMM 0", "ChannelA1"), ("DIMM 1", "ChannelA2")),
            (("DIMM 0", "ChannelA ChannelB"), ("DIMM 1", "ChannelA")),
            (("Node0-ChannelA-DIMM0", ""), ("Node1-ChannelA-DIMM1", "")),
            (
                ("Bottom-Slot 1(left)", "BANK 0"),
                ("Bottom-Slot 2(right)", "BANK 1"),
            ),
            (("DIMM_A1", "Unknown"), ("DIMM_A2", "Unknown")),
            (("CHANNEL A", ""), ("CHANNEL A", "")),
        ] {
            let mut pair = [module(a.0, a.1), module(b.0, b.1)];
            for _ in 0..2 {
                assert_eq!(layout(&pair), ChannelLayout::Unknown, "{pair:?}");
                pair.reverse();
            }
        }
        let mut other = module("DIMM_A2", "");
        other.array_handle = 1;
        assert_eq!(
            layout(&[module("DIMM_A1", ""), other]),
            ChannelLayout::Unknown
        );
        assert_eq!(
            layout(&[
                module("DIMM_A1", ""),
                module("DIMM_A2", ""),
                module("Unknown", "")
            ]),
            ChannelLayout::Unknown
        );
    }

    #[test]
    fn type_17_units_form_factor_and_extended_size() {
        let mut small = dimm("DIMM_A1", "BANK 0", 0x8400, 0x1a, 0, 0);
        small[0x0e] = 0x0d;
        let mut large = dimm("DIMM_A2", "BANK 0", 0x7fff, 0x1a, 0, 0);
        large[0x1c..0x20].copy_from_slice(&65536u32.to_le_bytes());
        let modules = parse_smbios(&table(&[small, large]));
        assert_eq!(modules[0].form_factor, 0x0d);
        assert_eq!(modules[0].capacity_bytes, 1 << 20);
        assert_eq!(modules[1].capacity_bytes, 64 << 30);
        assert_eq!(layout(&modules), ChannelLayout::Unknown);
    }

    #[test]
    fn incomplete_table_never_reports_a_surviving_single_stick() {
        let first = dimm("DIMM_A1", "BANK 0", 8192, 0x1a, 0, 0);
        let second = dimm("DIMM_B1", "BANK 0", 8192, 0x1a, 0, 0);
        let mut truncated = table(&[first.clone(), second.clone()]);
        truncated.pop();
        assert!(parse_smbios(&truncated).is_empty());
        let mut bad_index = second.clone();
        bad_index[0x11] = 10;
        let mut short = second.clone();
        short.pop();
        for invalid in [
            bad_index,
            short,
            vec![17, 4, 0, 0, 0, 0],
            dimm("DIMM_B1", "BANK 0", 0xffff, 0x1a, 0, 0),
        ] {
            assert!(parse_smbios(&table(&[first.clone(), invalid])).is_empty());
        }
    }

    #[test]
    fn labels_name_the_detected_layout() {
        assert_eq!(
            layout_label(&ChannelLayout::Unknown),
            "channel layout not reported"
        );
        assert_eq!(
            layout_label(&ChannelLayout::Single),
            "1 socketed module detected"
        );
        assert_eq!(
            layout_label(&ChannelLayout::SameChannel('A')),
            "all modules on channel A",
        );
        assert_eq!(
            layout_label(&ChannelLayout::Multi {
                modules: 2,
                channels: 2
            }),
            "2 channels populated",
        );
        assert_eq!(
            layout_label(&ChannelLayout::Multi {
                modules: 4,
                channels: 4
            }),
            "4 channels populated",
        );
    }

    #[test]
    fn memory_type_names_cover_common_dimm_generations() {
        assert_eq!(memory_type_name(0x1a), "DDR4");
        assert_eq!(memory_type_name(0x22), "DDR5");
        assert_eq!(memory_type_name(0x18), "DDR3");
        assert_eq!(memory_type_name(0), "unknown");
    }

    fn dimm(
        locator: &str,
        bank: &str,
        size_mb: u16,
        memory_type: u8,
        speed: u16,
        configured: u16,
    ) -> Vec<u8> {
        let mut out = vec![0u8; 0x22];
        out[0] = 17;
        let formatted_len = out.len() as u8;
        out[1] = formatted_len;
        out[0x0c..0x0e].copy_from_slice(&size_mb.to_le_bytes());
        out[0x0e] = 0x09;
        out[0x10] = 1; // device locator string
        out[0x11] = 2; // bank locator string
        out[0x12] = memory_type;
        out[0x15..0x17].copy_from_slice(&speed.to_le_bytes());
        out[0x20..0x22].copy_from_slice(&configured.to_le_bytes());
        out.extend_from_slice(locator.as_bytes());
        out.push(0);
        out.extend_from_slice(bank.as_bytes());
        out.push(0);
        out.push(0);
        out
    }

    fn table(structures: &[Vec<u8>]) -> Vec<u8> {
        let body: Vec<u8> = structures.iter().flatten().copied().collect();
        let mut out = vec![0u8; 8];
        out[1] = 3; // SMBIOS 3.3
        out[2] = 3;
        out[4..8].copy_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn smbios_type_17_reads_slots_sizes_types_and_configured_speed() {
        let raw = table(&[
            dimm("DIMM 0", "P0 CHANNEL A", 16384, 0x1a, 2667, 2667),
            dimm("DIMM 0", "P0 CHANNEL B", 8192, 0x1a, 3200, 2667),
        ]);
        let modules = parse_smbios(&raw);
        assert_eq!(modules.len(), 2);
        assert_eq!(modules[0].locator, "DIMM 0");
        assert_eq!(modules[0].bank, "P0 CHANNEL A");
        assert_eq!(modules[0].capacity_bytes, 16 << 30);
        assert_eq!(modules[0].memory_type, 0x1a);
        assert_eq!(modules[0].speed_mts, 2667);
        assert_eq!(modules[1].bank, "P0 CHANNEL B");
        assert_eq!(modules[1].capacity_bytes, 8 << 30);
        // The configured speed (2667) wins over the module's rated 3200.
        assert_eq!(modules[1].speed_mts, 2667);
        assert_eq!(
            layout(&modules),
            ChannelLayout::Multi {
                modules: 2,
                channels: 2
            },
        );
    }

    #[test]
    fn smbios_skips_empty_slots_and_falls_back_to_rated_speed() {
        let raw = table(&[
            dimm("DIMM 0", "BANK 0", 0, 0x1a, 3200, 3200),
            dimm("DIMM 1", "BANK 0", 8192, 0x1a, 3200, 0),
            dimm("DIMM 2", "BANK 0", 8192, 0x1a, 3200, 0xffff),
        ]);
        let modules = parse_smbios(&raw);
        assert_eq!(modules.len(), 2);
        assert_eq!(modules[0].locator, "DIMM 1");
        assert_eq!(modules[0].speed_mts, 3200);
        assert_eq!(modules[1].locator, "DIMM 2");
        assert_eq!(modules[1].speed_mts, 3200);
        assert!(parse_smbios(&[]).is_empty());
        assert!(parse_smbios(&[0u8; 8]).is_empty());
    }
}
