// /dev/uhid: 届いた report をカーネルに渡して、キーボード、マウス、コントローラーにする (Linux の uhid と同じ形)
use super::hci::{Addr, show};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::{AsRawFd, RawFd};

const CREATE2: u32 = 11;
const INPUT2: u32 = 12;
const GET_REPORT_REPLY: u32 = 10;
const SET_REPORT_REPLY: u32 = 14;
const BUS_BLUETOOTH: u16 = 5;
const EIO: u16 = 5;

/// カーネルから
pub enum Ask {
    /// 装置へ送る report (種類: 1 は OUTPUT、0 は FEATURE)
    Output(u8, Vec<u8>),
    /// 聞く: 番号、report の番号、種類 (0 は FEATURE、1 は OUTPUT、2 は INPUT)
    Get(u32, u8, u8),
    Set(u32, u8, Vec<u8>),
    Other,
}

pub struct Uhid {
    file: File,
    /// report の番号ごとの、いちばん新しいもの (切れたときに、押したままのものを離す)
    last: BTreeMap<u8, Vec<u8>>,
    numbered: bool,
}

impl Uhid {
    pub fn new(name: &str, adapter: &Addr, addr: &Addr, id: (u16, u16, u16), rd: &[u8]) -> Result<Uhid, String> {
        let file = OpenOptions::new().read(true).write(true).open("/dev/uhid").map_err(|e| format!("/dev/uhid: {}", e))?;
        let mut b = CREATE2.to_le_bytes().to_vec();
        let mut text = |s: &str, n: usize| {
            let at = b.len();
            b.extend(&s.as_bytes()[..s.floor_char_boundary(n - 1)]);
            b.resize(at + n, 0);
        };
        text(name, 128);
        text(&show(adapter).to_lowercase(), 64);
        text(&show(addr).to_lowercase(), 64);
        b.extend((rd.len() as u16).to_le_bytes());
        b.extend(BUS_BLUETOOTH.to_le_bytes());
        // vendor、product、version、country
        for v in [id.0, id.1, id.2, 0] {
            b.extend((v as u32).to_le_bytes());
        }
        b.extend(rd);
        (&file).write_all(&b).map_err(|e| format!("/dev/uhid: {}", e))?;
        // Report ID の item があるか
        let (mut i, mut numbered) = (0, false);
        while i < rd.len() {
            numbered |= rd[i] & 0xfc == 0x84;
            i += 1 + if rd[i] == 0xfe { 2 + *rd.get(i + 1).unwrap_or(&0) as usize } else { [0, 1, 2, 4][rd[i] as usize & 3] };
        }
        Ok(Uhid { file, last: BTreeMap::new(), numbered })
    }

    pub fn fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }

    fn put(&self, typ: u32, head: &[&[u8]]) {
        let mut b = typ.to_le_bytes().to_vec();
        head.iter().for_each(|h| b.extend(*h));
        let _ = (&self.file).write(&b);
    }

    /// 届いた report (番号のあるものは、はじめの 1 バイト)
    pub fn input(&mut self, b: &[u8]) {
        self.put(INPUT2, &[&(b.len() as u16).to_le_bytes(), b]);
        let k = if self.numbered { b.first().copied().unwrap_or(0) } else { 0 };
        let l = self.last.entry(k).or_default();
        l.clear();
        l.extend(b);
    }

    /// 押したままのものを離す
    pub fn release(&mut self) {
        for (_, mut b) in std::mem::take(&mut self.last) {
            b.iter_mut().skip(self.numbered as usize).for_each(|b| *b = 0);
            self.put(INPUT2, &[&(b.len() as u16).to_le_bytes(), &b]);
        }
    }

    pub fn got(&self, id: u32, r: Option<&[u8]>) {
        let (err, b) = r.map_or((EIO, &[][..]), |b| (0, b));
        self.put(GET_REPORT_REPLY, &[&id.to_le_bytes(), &err.to_le_bytes(), &(b.len() as u16).to_le_bytes(), b]);
    }

    pub fn set_done(&self, id: u32, ok: bool) {
        self.put(SET_REPORT_REPLY, &[&id.to_le_bytes(), &if ok { 0 } else { EIO }.to_le_bytes()]);
    }

    /// カーネルから来たものを読む
    pub fn parse(b: &[u8]) -> Ask {
        let u16at = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as usize;
        if b.len() < 4380 {
            return Ask::Other;
        }
        let id = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
        match u32::from_le_bytes([b[0], b[1], b[2], b[3]]) {
            // struct uhid_output_req: data[4096]、size、rtype
            6 => Ask::Output(b[4102], b[4..4 + u16at(4100).min(4096)].to_vec()),
            9 => Ask::Get(id, b[8], b[9]),
            13 => Ask::Set(id, b[9], b[12..12 + u16at(10).min(4096)].to_vec()),
            _ => Ask::Other,
        }
    }
}
