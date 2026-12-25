use crate::*;
pub const MAX_PACKET: usize = 512;
const HEADER: usize = 24;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub run: u64,
    pub sequence: u64,
    pub channels: u8,
    pub payload: Vec<u8>,
}
impl Packet {
    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.run == 0
            || self.sequence == u64::MAX
            || !(1..=2).contains(&self.channels)
            || self.payload.is_empty()
            || self.payload.len() > MAX_PACKET - HEADER
        {
            return Err(invalid("Invalid audio packet"));
        }
        let mut out = Vec::with_capacity(HEADER + self.payload.len());
        out.extend_from_slice(b"YAP1");
        out.push(self.channels);
        out.extend_from_slice(&[0; 3]);
        out.extend_from_slice(&self.run.to_be_bytes());
        out.extend_from_slice(&self.sequence.to_be_bytes());
        out.extend_from_slice(&self.payload);
        Ok(out)
    }
    pub fn decode(data: &[u8]) -> Result<Self> {
        if data.len() <= HEADER
            || data.len() > MAX_PACKET
            || &data[..4] != b"YAP1"
            || data[5..8] != [0; 3]
        {
            return Err(invalid("Invalid audio framing"));
        }
        let p = Self {
            channels: data[4],
            run: u64::from_be_bytes(data[8..16].try_into()?),
            sequence: u64::from_be_bytes(data[16..24].try_into()?),
            payload: data[24..].to_vec(),
        };
        p.encode()?;
        Ok(p)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fixed_bounded_frames_reject_truncation_and_unknown_fields() {
        let p = Packet {
            run: 1,
            sequence: 4,
            channels: 2,
            payload: vec![1; 120],
        };
        let bytes = p.encode().unwrap();
        assert_eq!(Packet::decode(&bytes).unwrap(), p);
        for end in 0..=24 {
            assert!(Packet::decode(&bytes[..end]).is_err());
        }
        let mut bad = bytes.clone();
        bad[5] = 1;
        assert!(Packet::decode(&bad).is_err());
        let mut bad = p;
        bad.payload = vec![0; MAX_PACKET];
        assert!(bad.encode().is_err());
    }
}
