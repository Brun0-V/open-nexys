//! Configuration frames → `.bit` file.
//!
//! Emits the same packet sequence BitGen uses for non-compressed Spartan-3E
//! bitstreams (UG332, "Configuration Details"):
//!
//! ```text
//! dummy, sync, CMD RCRC, FLR, COR, IDCODE, MASK, CMD SWITCH, FAR 0, CMD WCFG,
//! FDRI (all frames + 1 pad frame) + auto-CRC, CMD GRESTORE, CMD DGHIGH,
//! NOP x frame-length, CMD START, CTL, CRC, CMD DESYNCH, NOP x4
//! ```

use prjcombine_virtex2::bitstream::{Bitstream, Reg};

const REG_CRC: u32 = 0;
const REG_FAR: u32 = 1;
const REG_FDRI: u32 = 2;
const REG_CMD: u32 = 4;
const REG_CTL: u32 = 5;
const REG_MASK: u32 = 6;
const REG_COR: u32 = 9;
const REG_FLR: u32 = 0xb;
const REG_IDCODE: u32 = 0xe;

const CMD_NULL: u32 = 0;
const CMD_WCFG: u32 = 1;
const CMD_DGHIGH: u32 = 3;
const CMD_START: u32 = 5;
const CMD_RCRC: u32 = 7;
const CMD_SWITCH: u32 = 9;
const CMD_GRESTORE: u32 = 10;
const CMD_DESYNCH: u32 = 13;

const NOP: u32 = 0x2000_0000;

/// The 16-bit configuration CRC used by Virtex-II / Spartan-3 / Spartan-3E.
#[derive(Default)]
struct Crc(u32);

impl Crc {
    fn update(&mut self, reg: u32, val: u32) {
        const POLY: u32 = 0xa001;
        for i in 0..32 {
            let bit = (val >> i & 1) ^ (self.0 & 1);
            self.0 >>= 1;
            if bit != 0 {
                self.0 ^= POLY;
            }
        }
        for i in 0..5 {
            let bit = (reg >> i & 1) ^ (self.0 & 1);
            self.0 >>= 1;
            if bit != 0 {
                self.0 ^= POLY;
            }
        }
    }
}

struct Writer {
    words: Vec<u32>,
    crc: Crc,
}

impl Writer {
    fn write_reg(&mut self, reg: u32, vals: &[u32]) {
        assert!(vals.len() < 0x800);
        self.words.push(1 << 29 | 2 << 27 | reg << 13 | vals.len() as u32);
        for &v in vals {
            self.words.push(v);
            self.crc.update(reg, v);
        }
    }

    fn cmd(&mut self, cmd: u32) {
        self.write_reg(REG_CMD, &[cmd]);
        if cmd == CMD_RCRC {
            self.crc = Crc::default();
        }
    }
}

/// Serialise the frames and registers of `bs` into raw configuration data (the payload of
/// a `.bit` file). Registers that are missing from `bs` get BitGen's defaults for a
/// JTAG-configured Spartan-3E.
pub fn encode(bs: &Bitstream) -> Vec<u8> {
    let frame_words = bs.frame_len / 32;
    assert_eq!(bs.frame_len % 32, 0, "Spartan-3E frames are a whole number of words");
    let reg = |r: Reg, default: u32| bs.regs.get(&r).copied().unwrap_or(default);

    let mut w = Writer { words: vec![0xffff_ffff, 0xaa99_5566], crc: Crc::default() };
    w.cmd(CMD_RCRC);
    w.write_reg(REG_FLR, &[(frame_words - 1) as u32]);
    w.write_reg(REG_COR, &[reg(Reg::Cor0, 0x0000_31e5)]);
    w.write_reg(REG_IDCODE, &[reg(Reg::Idcode, 0x01c2_2093)]);
    w.write_reg(REG_MASK, &[0]);
    w.cmd(if bs.regs.contains_key(&Reg::FakeHasSwitch) || !bs.regs.contains_key(&Reg::Cor0) {
        CMD_SWITCH
    } else {
        CMD_NULL
    });
    w.write_reg(REG_FAR, &[0]);
    w.cmd(CMD_WCFG);

    // FDRI: a type-1 header with no data, then a type-2 header carrying every frame plus
    // one pad frame that flushes the frame buffer.
    let nframes = bs.frame_info.len();
    let total = (nframes + 1) * frame_words;
    w.words.push(1 << 29 | 2 << 27 | REG_FDRI << 13);
    w.words.push(2 << 29 | 2 << 27 | total as u32);
    for fi in 0..=nframes {
        for i in 0..frame_words {
            let mut word = 0u32;
            if fi < nframes {
                let base = fi * bs.frame_len + bs.frame_len - (i + 1) * 32;
                for j in 0..32 {
                    if bs.frame_data[base + j] {
                        word |= 1 << j;
                    }
                }
            }
            w.words.push(word);
            w.crc.update(REG_FDRI, word);
        }
    }
    // Auto-CRC after the frame data; the running CRC restarts afterwards.
    w.words.push(w.crc.0);
    w.crc = Crc::default();

    w.cmd(CMD_GRESTORE);
    w.cmd(CMD_DGHIGH);
    w.words.extend(std::iter::repeat_n(NOP, frame_words));
    w.cmd(CMD_START);
    w.write_reg(REG_CTL, &[reg(Reg::Ctl0, 0)]);
    let crc = w.crc.0;
    w.write_reg(REG_CRC, &[crc]);
    w.cmd(CMD_DESYNCH);
    w.words.extend([NOP; 4]);

    w.words.iter().flat_map(|x| x.to_be_bytes()).collect()
}

/// Wrap configuration data in the `.bit` container that Adept, iMPACT and openFPGALoader
/// expect.
pub fn bit_file(payload: &[u8], design: &str, part: &str, date: &str, time: &str) -> Vec<u8> {
    let mut out = vec![0x00, 0x09, 0x0f, 0xf0, 0x0f, 0xf0, 0x0f, 0xf0, 0x0f, 0xf0, 0x00, 0x00, 0x01];
    for (tag, s) in [(b'a', design), (b'b', part), (b'c', date), (b'd', time)] {
        out.push(tag);
        out.extend(((s.len() + 1) as u16).to_be_bytes());
        out.extend(s.as_bytes());
        out.push(0);
    }
    out.push(b'e');
    out.extend((payload.len() as u32).to_be_bytes());
    out.extend(payload);
    out
}
