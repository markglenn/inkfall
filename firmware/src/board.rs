//! Xteink X4 Pro pin map. See docs/hardware-x4pro.md for sources and caveats.
#![allow(dead_code)]

pub mod epd {
    pub const SCLK: u8 = 12;
    pub const MOSI: u8 = 11;
    pub const CS: u8 = 13;
    pub const DC: u8 = 18;
    pub const RST: u8 = 14;
    /// Input, HIGH while the controller is busy.
    pub const BUSY: u8 = 6;
    pub const SPI_HZ: u32 = 16_000_000;
}

pub mod i2c {
    pub const SDA: u8 = 39;
    pub const SCL: u8 = 38;
    pub const HZ: u32 = 400_000;
    pub const GT911_ADDR: u8 = 0x5D;
    pub const RTC_BM8563_ADDR: u8 = 0x51;
    pub const GAUGE_CW2017_ADDR: u8 = 0x63;
}

pub mod touch {
    pub const INT: u8 = 10;
    pub const RST: u8 = 4;
    /// Must be driven LOW to power the GT911 (with `power::PERIPH_RAIL` HIGH).
    pub const POWER_EN_N: u8 = 2;
}

pub mod power {
    /// Peripheral rail; hold HIGH from boot.
    pub const PERIPH_RAIL: u8 = 1;
    /// Charger status input, HIGH = charging.
    pub const CHARGING: u8 = 21;
}

pub mod buttons {
    /// Active-low with pull-up. GPIO0 is also the boot strap pin.
    pub const LEFT: u8 = 0;
    pub const RIGHT: u8 = 7;
    pub const POWER: u8 = 3;
}

pub mod sd {
    /// SDMMC slot 1, 1-bit mode.
    pub const CLK: u8 = 41;
    pub const CMD: u8 = 42;
    pub const DAT0: u8 = 40;
    /// Active-low power enable: pulse HIGH 80 ms, LOW 120 ms before each mount; leave LOW.
    pub const POWER_EN_N: u8 = 5;
}

pub mod frontlight {
    pub const COOL: u8 = 8;
    pub const WARM: u8 = 9;
    pub const PWM_HZ: u32 = 25_000;
    pub const PWM_BITS: u8 = 10;
}
