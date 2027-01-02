//! AES MESS_OUT. The queue contains pointers and inline lists. Bound the
//! total work even if a list is recursive or has no terminator.
//! https://wiki.neogeodev.org/index.php/MESS_OUT
use super::system::Board;
use m68k::Bus;

const BASE: u32 = 0x10ff00;
const POINTER: u32 = 0x10fdbe;

impl Board {
    pub fn messages(&mut self) {
        if self.read8(0x10fdc2) != 0 {
            return;
        }
        let end = self.read32(POINTER);
        if !(BASE..=0x110000).contains(&end) || end & 1 != 0 || !self.drain_messages(end) {
            self.fault = Some(0xc004ce);
        }
        self.write32(POINTER, BASE);
    }

    fn drain_messages(&mut self, end: u32) -> bool {
        let mut queue = BASE;
        let mut format = 0;
        let mut limit = 0xff;
        let mut source = 0u32;
        let mut budget = 8192usize;
        while queue + 4 <= end {
            let ptr = self.read32(queue);
            queue += 4;
            let mut cursor = if ptr == 0 { queue } else { ptr };
            let mut returns = [0; 5];
            let mut depth = 0;
            loop {
                if budget == 0 {
                    return false;
                }
                budget -= 1;
                let command = self.read16(cursor);
                cursor = cursor.wrapping_add(2);
                match command & 255 {
                    0 => break,
                    1 => {
                        format = command >> 8;
                        limit = self.read16(cursor);
                        cursor = cursor.wrapping_add(2);
                    }
                    2 => self.video.write(4, command >> 8),
                    3 | 5 => {
                        let address = self.read16(cursor);
                        cursor = cursor.wrapping_add(2);
                        if command & 255 == 3 {
                            self.video.write(0, address);
                        } else {
                            self.video.add_address(address);
                        }
                    }
                    4 | 6 | 7 => {
                        let inline = command & 255 == 7;
                        if inline {
                            source = cursor;
                        } else if command & 255 == 4 {
                            source = self.read32(cursor);
                            cursor = cursor.wrapping_add(4);
                        }
                        let bytes = format & 2 == 0;
                        let count = if bytes { limit & 255 } else { limit };
                        let bounded = format & 1 != 0;
                        let mut n = 0;
                        while !bounded || n < count {
                            if budget == 0 {
                                return false;
                            }
                            budget -= 1;
                            let value = if bytes {
                                let data = self.read8(source);
                                source = source.wrapping_add(1);
                                (limit & 0xff00) | u16::from(data)
                            } else {
                                let data = self.read16(source);
                                source = source.wrapping_add(2);
                                data
                            };
                            if !bounded && value == limit {
                                break;
                            }
                            self.video.write(2, value);
                            n += 1;
                        }
                        if inline {
                            cursor = source.wrapping_add(1) & !1;
                        }
                    }
                    10 if depth < returns.len() => {
                        returns[depth] = cursor.wrapping_add(4);
                        depth += 1;
                        cursor = self.read32(cursor);
                    }
                    11 if depth > 0 => {
                        depth -= 1;
                        cursor = returns[depth];
                    }
                    12 | 13 => {
                        let mut value = self.read16(cursor);
                        cursor = cursor.wrapping_add(2);
                        for _ in 0..command >> 8 {
                            if budget == 0 {
                                return false;
                            }
                            budget -= 1;
                            self.video.write(2, value);
                            if command & 1 != 0 {
                                value = (value & 0xff00) | (value.wrapping_add(1) & 255);
                            }
                        }
                    }
                    _ => return false,
                }
            }
            if ptr == 0 {
                queue = cursor;
            }
        }
        true
    }
}
