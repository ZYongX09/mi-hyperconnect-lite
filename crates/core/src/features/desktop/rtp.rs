const TS_SIZE: usize = 188;
const BAD_ADAPTATION: &str = "invalid MPEG-TS adaptation field";

/// One already negotiated, unprotected TCP session. No reassembly or resync.
#[derive(Default)]
pub(super) struct TransportStream {
    last: Option<(u32, u16)>, // SSRC and sequence of the last accepted packet
}

impl TransportStream {
    /// Pass one complete channel-0 RTP packet, without the interleaved header.
    /// Returns borrowed TS packets, or None for a repeat. Stop the session on error.
    pub(super) fn push<'a>(&mut self, packet: &'a [u8]) -> Result<Option<&'a [u8]>, &'static str> {
        if packet.len() > u16::MAX as usize {
            return Err("oversized interleaved RTP packet");
        }
        let (header, body) = packet.split_first_chunk::<12>().ok_or("short RTP header")?;
        // The marker bit is independent of the static MP2T payload type.
        if header[0] >> 6 != 2 || header[1] & 0x7f != 33 {
            return Err("unsupported RTP version or payload type");
        }
        let seq = u16::from_be_bytes([header[2], header[3]]);
        let ssrc = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
        let payload = rtp_payload(header[0], body)?;
        let (packets, remainder) = payload.as_chunks::<TS_SIZE>();
        if packets.is_empty() || !remainder.is_empty() {
            return Err("invalid MPEG-TS payload length");
        }
        for ts in packets {
            validate_ts(ts)?;
        }

        // Validate even repeats, and never bind or advance on a rejected packet.
        if let Some((source, last)) = self.last {
            if source != ssrc {
                return Err("RTP source changed");
            }
            if seq == last {
                return Ok(None);
            }
            if seq != last.wrapping_add(1) {
                return Err("RTP sequence discontinuity");
            }
        }
        self.last = Some((ssrc, seq));
        Ok(Some(payload))
    }
}

fn rtp_payload(flags: u8, body: &[u8]) -> Result<&[u8], &'static str> {
    let mut data = body
        .get(4 * usize::from(flags & 0x0f)..)
        .ok_or("short RTP CSRC list")?;
    if flags & 0x10 != 0 {
        let (ext, rest) = data.split_first_chunk::<4>().ok_or("short RTP extension")?;
        // The length counts 32-bit words after the extension header, not bytes.
        let words = u16::from_be_bytes([ext[2], ext[3]]);
        data = rest
            .get(4 * usize::from(words)..)
            .ok_or("short RTP extension")?;
    }
    if flags & 0x20 != 0 {
        let count = usize::from(*data.last().ok_or("missing RTP padding")?);
        if count == 0 || count >= data.len() {
            return Err("invalid RTP padding");
        }
        data = &data[..data.len() - count];
    }
    Ok(data)
}

fn validate_ts(ts: &[u8; TS_SIZE]) -> Result<(), &'static str> {
    if ts[0] != 0x47 || ts[1] & 0x80 != 0 {
        return Err("invalid MPEG-TS sync or transport error");
    }
    let pid = u16::from_be_bytes([ts[1] & 0x1f, ts[2]]);
    if ts[3] & 0xc0 != 0 || pid == 1 {
        return Err("scrambled or conditional-access MPEG-TS");
    }
    let payload = match (ts[3] & 0x30, ts[4]) {
        (0x10, _) => &ts[4..],
        // Adaptation only must fill the packet; with payload leave at least one byte.
        (0x20, 183) | (0x30, 0..=182) => {
            let (field, payload) = ts[5..].split_at(usize::from(ts[4]));
            validate_adaptation(field)?;
            payload
        }
        _ => return Err(BAD_ADAPTATION),
    };

    // A PES unit may signal scrambling independently of TS. Don't forward a
    // split header or an opaque PES extension. PSI does not use the PES prefix.
    if ts[1] & 0x40 != 0 {
        if payload.len() < 3 {
            return Err("short MPEG-TS unit start");
        }
        if payload.starts_with(&[0, 0, 1]) {
            let (pes, rest) = payload.split_first_chunk::<9>().ok_or("short PES header")?;
            if !matches!(pes[3], 0xbd | 0xc0..=0xef)
                || pes[6] & 0xf0 != 0x80
                || pes[7] & 1 != 0
                || usize::from(pes[8]) > rest.len()
            {
                return Err("unsupported or scrambled PES header");
            }
        }
    }
    Ok(())
}

fn validate_adaptation(field: &[u8]) -> Result<(), &'static str> {
    let Some((&flags, rest)) = field.split_first() else {
        return Ok(());
    };
    // PCR and OPCR occupy six bytes each; splice_countdown occupies one.
    let fixed = 6 * (flags & 0x18).count_ones() as usize + usize::from(flags & 0x04 != 0);
    let mut rest = rest.get(fixed..).ok_or(BAD_ADAPTATION)?;
    if flags & 0x02 != 0 {
        (_, rest) = length_prefixed(rest)?; // opaque transport private data
    }
    if flags & 0x01 != 0 {
        let (extension, trailing) = length_prefixed(rest)?;
        if let Some((&options, fields)) = extension.split_first() {
            // LTW, piecewise rate, seamless splice, in that order.
            let needed = 2 * usize::from(options & 0x80 != 0)
                + 3 * usize::from(options & 0x40 != 0)
                + 5 * usize::from(options & 0x20 != 0);
            if fields.len() < needed {
                return Err(BAD_ADAPTATION);
            }
        }
        rest = trailing;
    }
    if rest.iter().any(|&byte| byte != 0xff) {
        return Err(BAD_ADAPTATION);
    }
    Ok(())
}

fn length_prefixed(bytes: &[u8]) -> Result<(&[u8], &[u8]), &'static str> {
    let (&len, rest) = bytes.split_first().ok_or(BAD_ADAPTATION)?;
    rest.split_at_checked(usize::from(len))
        .ok_or(BAD_ADAPTATION)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts() -> [u8; TS_SIZE] {
        let mut ts = [0xff; TS_SIZE];
        ts[..4].copy_from_slice(&[0x47, 0x01, 0x00, 0x10]);
        ts
    }

    fn rtp(seq: u16, data: &[u8]) -> Vec<u8> {
        let mut packet = vec![0x80, 33, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8];
        packet[2..4].copy_from_slice(&seq.to_be_bytes());
        packet.extend_from_slice(data);
        packet
    }

    #[test]
    fn borrows_only_ts_after_csrc_and_five_word_extension() {
        let mut packet = rtp(7, &[0; 8]);
        packet[0] = 0xb2; // padding, extension, two CSRCs
        packet[1] |= 0x80;
        packet.extend([0xbe, 0xde, 0, 5]);
        packet.extend([0xab; 20]);
        let offset = packet.len();
        packet.extend(ts());
        packet.extend(ts());
        packet.extend([0, 1, 2, 4]);
        let payload = TransportStream::default().push(&packet).unwrap().unwrap();
        assert!(std::ptr::eq(payload, &packet[offset..offset + 2 * TS_SIZE]));
    }

    #[test]
    fn rejects_bad_rtp_headers_lengths_and_padding() {
        let packet = rtp(1, &ts());
        for end in 0..packet.len() {
            assert!(TransportStream::default().push(&packet[..end]).is_err());
        }
        for (flags, pt) in [(0x40, 33), (0xc0, 33), (0x80, 96), (0x80, 200), (b'$', 0)] {
            let mut bad = packet.clone();
            bad[..2].copy_from_slice(&[flags, pt]);
            assert!(TransportStream::default().push(&bad).is_err());
        }
        for (flags, data) in [
            (0x8f, &[0; 59][..]),
            (0x90, &[0, 0, 0]),
            (0x90, &[0, 0, 0xff, 0xff]),
            (0xa0, &[]),
            (0xa0, &[0]),
            (0xa0, &[1]),
            (0xa0, &[2]),
        ] {
            let mut bad = rtp(1, data);
            bad[0] = flags;
            assert!(TransportStream::default().push(&bad).is_err());
        }
        let oversized = rtp(1, &ts().repeat(349));
        assert!(TransportStream::default().push(&oversized).is_err());
        let mut zero_padding = packet;
        zero_padding[0] |= 0x20;
        *zero_padding.last_mut().unwrap() = 0;
        assert!(TransportStream::default().push(&zero_padding).is_err());
    }

    #[test]
    fn rejects_the_entire_payload_if_any_ts_packet_is_invalid() {
        for (index, value) in [
            (0, 0),
            (1, 0x80),
            (2, 1),
            (3, 0x00),
            (3, 0x50),
            (3, 0x90),
            (3, 0xd0),
        ] {
            let mut second = ts();
            if index == 2 {
                second[1] = 0; // PID 1 is the conditional access table
            }
            second[index] = value;
            let bad = rtp(1, &[ts(), second].concat());
            assert!(TransportStream::default().push(&bad).is_err());
        }
    }

    #[test]
    fn checks_adaptation_boundaries_optional_fields_and_stuffing() {
        for (control, len, valid) in [
            (0x20, 182, false),
            (0x20, 183, true),
            (0x20, 184, false),
            (0x30, 0, true),
            (0x30, 182, true),
            (0x30, 183, false),
            (0x30, 255, false),
        ] {
            let mut t = ts();
            t[3..6].copy_from_slice(&[control, len, 0]);
            assert_eq!(validate_ts(&t).is_ok(), valid);
        }
        for field in [
            &[0x10, 0, 0, 0, 0, 0][..],
            &[0x08],
            &[0x04],
            &[0x02, 2, 0],
            &[0x01, 2, 0],
            &[0x01, 1, 0x80],
            &[0, 0],
        ] {
            assert!(validate_adaptation(field).is_err());
        }
        assert!(validate_adaptation(&[0x03, 1, 42, 3, 0x9f, 0, 0, 0xff]).is_ok());
    }

    #[test]
    fn checks_pes_scrambling_at_the_actual_payload_start() {
        let mut t = ts();
        t[1] |= 0x40;
        t[3..6].copy_from_slice(&[0x30, 1, 0]);
        t[6..15].copy_from_slice(&[0, 0, 1, 0xe0, 0, 0, 0x80, 0, 0]);
        assert!(validate_ts(&t).is_ok());
        for (flags, options, len) in [(0xa0, 0, 0), (0x80, 1, 0), (0x80, 0, 174)] {
            t[12..15].copy_from_slice(&[flags, options, len]);
            assert!(validate_ts(&t).is_err());
        }
        t[4] = 177;
        t[6..182].fill(0xff);
        t[182..].copy_from_slice(&[0, 0, 1, 0xe0, 0, 0]);
        assert!(validate_ts(&t).is_err());
    }

    #[test]
    fn one_source_in_tcp_order_wraps_but_does_not_resync() {
        let mut stream = TransportStream::default();
        let first = rtp(u16::MAX, &ts());
        let mut other = first.clone();
        other[11] ^= 1;
        other[12] = 0;
        assert!(stream.push(&other).is_err());
        assert_eq!(stream.push(&first), Ok(Some(&first[12..])));
        assert_eq!(stream.push(&first), Ok(None));
        other[12] = 0x47;
        assert!(stream.push(&other).is_err());
        let mut scrambled = ts();
        scrambled[3] |= 0x80;
        assert!(stream.push(&rtp(u16::MAX, &scrambled)).is_err());
        assert!(stream.push(&rtp(0, &scrambled)).is_err());
        assert!(stream.push(&rtp(1, &ts())).is_err());
        assert!(stream.push(&rtp(0, &ts())).unwrap().is_some());
        assert!(stream.push(&first).is_err());
        assert!(stream.push(&rtp(1, &ts())).unwrap().is_some());
        assert!(stream.push(&rtp(0, &ts())).is_err());
    }
}
