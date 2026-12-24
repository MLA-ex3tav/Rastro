//! Mensajes del lector elevado hacia la aplicación. Van en un solo sentido.

use std::io::{self, Read, Write};

#[derive(Debug, PartialEq)]
pub enum Message {
    /// Empieza (o vuelve a empezar) la lectura de un volumen.
    Volume { root: String },
    Changes { root: String, records: Vec<Change> },
    /// Volumen leído entero. `live` indica si se seguirán sus cambios.
    Ready { root: String, live: bool },
    Failed { root: String },
    /// Permite al lector notar que la aplicación se cerró.
    Ping,
}

#[derive(Debug, PartialEq)]
pub enum Change {
    Upsert { id: u64, parent: u64, dir: bool, name: String },
    Remove { id: u64 },
}

const MAX_FRAME: usize = 16 << 20;

fn put_text(out: &mut Vec<u8>, text: &str) {
    out.extend((text.len() as u32).to_le_bytes());
    out.extend(text.as_bytes());
}

pub fn write(to: &mut impl Write, message: &Message) -> io::Result<()> {
    let mut out = vec![0; 4];
    match message {
        Message::Ping => out.push(0),
        Message::Volume { root } => {
            out.push(1);
            put_text(&mut out, root);
        }
        Message::Changes { root, records } => {
            out.push(2);
            put_text(&mut out, root);
            for record in records {
                match record {
                    Change::Remove { id } => {
                        out.push(0);
                        out.extend(id.to_le_bytes());
                    }
                    Change::Upsert { id, parent, dir, name } => {
                        out.push(1 + u8::from(*dir));
                        out.extend(id.to_le_bytes());
                        out.extend(parent.to_le_bytes());
                        put_text(&mut out, name);
                    }
                }
            }
        }
        Message::Ready { root, live } => {
            out.push(3 + u8::from(*live));
            put_text(&mut out, root);
        }
        Message::Failed { root } => {
            out.push(5);
            put_text(&mut out, root);
        }
    }
    let len = out.len() as u32 - 4;
    out[..4].copy_from_slice(&len.to_le_bytes());
    to.write_all(&out)
}

struct Cursor<'a>(&'a [u8]);

impl Cursor<'_> {
    fn take<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let (head, rest) = self.0.split_first_chunk::<N>().ok_or(io::ErrorKind::InvalidData)?;
        self.0 = rest;
        Ok(*head)
    }

    fn text(&mut self) -> io::Result<String> {
        let len = u32::from_le_bytes(self.take()?) as usize;
        let (head, rest) = self.0.split_at_checked(len).ok_or(io::ErrorKind::InvalidData)?;
        self.0 = rest;
        String::from_utf8(head.to_vec()).map_err(|_| io::ErrorKind::InvalidData.into())
    }
}

pub fn read(from: &mut impl Read) -> io::Result<Message> {
    let mut len = [0; 4];
    from.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut frame = vec![0; len];
    from.read_exact(&mut frame)?;
    let mut c = Cursor(&frame);
    Ok(match c.take::<1>()?[0] {
        0 => Message::Ping,
        1 => Message::Volume { root: c.text()? },
        2 => {
            let root = c.text()?;
            let mut records = Vec::new();
            while !c.0.is_empty() {
                let kind = c.take::<1>()?[0];
                let id = u64::from_le_bytes(c.take()?);
                records.push(match kind {
                    0 => Change::Remove { id },
                    1 | 2 => Change::Upsert { id, parent: u64::from_le_bytes(c.take()?), dir: kind == 2, name: c.text()? },
                    _ => return Err(io::ErrorKind::InvalidData.into()),
                });
            }
            Message::Changes { root, records }
        }
        kind @ (3 | 4) => Message::Ready { root: c.text()?, live: kind == 4 },
        5 => Message::Failed { root: c.text()? },
        _ => return Err(io::ErrorKind::InvalidData.into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_the_trip_and_garbage_is_refused() {
        let root = "D:\\".to_owned();
        let all = [
            Message::Ping,
            Message::Volume { root: root.clone() },
            Message::Changes {
                root: root.clone(),
                records: vec![Change::Remove { id: 7 }, Change::Upsert { id: u64::MAX, parent: 5, dir: true, name: "año".into() }],
            },
            Message::Ready { root: root.clone(), live: true },
            Message::Ready { root: root.clone(), live: false },
            Message::Failed { root },
        ];
        let mut bytes = Vec::new();
        all.iter().for_each(|m| write(&mut bytes, m).unwrap());
        let mut from = &bytes[..];
        all.iter().for_each(|m| assert_eq!(read(&mut from).unwrap(), *m));
        assert!(read(&mut from).is_err());
        assert!(read(&mut &[255u8; 8][..]).is_err());
        assert!(read(&mut &[6u8, 0, 0, 0, 1, 200, 0, 0, 0, 65][..]).is_err());
    }
}
