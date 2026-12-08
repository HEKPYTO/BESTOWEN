pub(crate) struct Mt {
    state: [u32; 624],
    index: usize,
}

impl Mt {
    pub(crate) fn with_python_seed(seed: u64) -> Self {
        let mut mt = Mt {
            state: [0; 624],
            index: 624,
        };
        mt.init_genrand(19650218);
        let mut key = Vec::new();
        let mut value = seed;
        loop {
            key.push(value as u32);
            value >>= 32;
            if value == 0 {
                break;
            }
        }
        let mut i = 1usize;
        let mut j = 0usize;
        for _ in 0..624.max(key.len()) {
            let prev = mt.state[i - 1];
            let mixed = (prev ^ (prev >> 30)).wrapping_mul(1664525);
            mt.state[i] = (mt.state[i] ^ mixed)
                .wrapping_add(key[j])
                .wrapping_add(j as u32);
            i += 1;
            j += 1;
            if i >= 624 {
                mt.state[0] = mt.state[623];
                i = 1;
            }
            if j >= key.len() {
                j = 0;
            }
        }
        for _ in 0..623 {
            let prev = mt.state[i - 1];
            let mixed = (prev ^ (prev >> 30)).wrapping_mul(1566083941);
            mt.state[i] = (mt.state[i] ^ mixed).wrapping_sub(i as u32);
            i += 1;
            if i >= 624 {
                mt.state[0] = mt.state[623];
                i = 1;
            }
        }
        mt.state[0] = 0x8000_0000;
        mt.index = 624;
        mt
    }

    fn init_genrand(&mut self, seed: u32) {
        self.state[0] = seed;
        for i in 1..624 {
            let prev = self.state[i - 1];
            self.state[i] = (prev ^ (prev >> 30))
                .wrapping_mul(1812433253)
                .wrapping_add(i as u32);
        }
        self.index = 624;
    }

    fn twist(&mut self) {
        for i in 0..624 {
            let x = (self.state[i] & 0x8000_0000) | (self.state[(i + 1) % 624] & 0x7fff_ffff);
            let mut xa = x >> 1;
            if x & 1 == 1 {
                xa ^= 0x9908_b0df;
            }
            self.state[i] = self.state[(i + 397) % 624] ^ xa;
        }
        self.index = 0;
    }

    fn gen_u32(&mut self) -> u32 {
        if self.index >= 624 {
            self.twist();
        }
        let mut y = self.state[self.index];
        self.index += 1;
        y ^= y >> 11;
        y ^= y.wrapping_shl(7) & 0x9d2c_5680;
        y ^= y.wrapping_shl(15) & 0xefc6_0000;
        y ^= y >> 18;
        y
    }

    fn getrandbits(&mut self, bits: u32) -> usize {
        if bits == 0 {
            return 0;
        }
        if bits < 32 {
            return (self.gen_u32() >> (32 - bits)) as usize;
        }
        let mut result = 0usize;
        let mut remaining = bits;
        while remaining > 0 {
            let take = remaining.min(32);
            let chunk = if take == 32 {
                self.gen_u32() as usize
            } else {
                (self.gen_u32() >> (32 - take)) as usize
            };
            result = (result << take) | chunk;
            remaining -= take;
        }
        result
    }

    pub(crate) fn randbelow(&mut self, n: usize) -> usize {
        if n == 0 {
            return 0;
        }
        let bits = usize::BITS - n.leading_zeros();
        loop {
            let r = self.getrandbits(bits);
            if r < n {
                return r;
            }
        }
    }
}
