# Xteink X4 Pro — hardware reference

Compiled 2026-12-13 for Inkfall bring-up. Pin data comes from the FreeInk SDK's
`docs/xteink-x4pro-support.md` (MIT, https://github.com/Free-Ink/freeink-sdk),
where it is marked confirmed on hardware unless noted. These are facts about the
board; we do not reuse FreeInk or CrossPoint code.

## SoC

ESP32-S3 (ESP32-S3R8): dual Xtensa LX7 @ 240 MHz, **16 MB flash, 8 MB PSRAM**.
Rust target: `xtensa-esp32s3-none-elf` (needs the Espressif toolchain via `espup`).

## Display — 800x480 1bpp e-paper, SPI (write-only)

| Signal | GPIO |
|---|---|
| SCLK | 12 |
| MOSI | 11 |
| CS | 13 |
| DC | 18 |
| RST | 14 |
| BUSY | 6 (input, busy = HIGH) |

The **controller varies by batch**: SSD1677 (early), UC8179, or UC8279. All of
them drive the same glass on the same pins. Identify the controller at boot: reset,
then read VER (`0x70`, 5 bytes) and FLG (`0x71`). The table below maps byte 2
of VER to a driver:

| VER[2] | Driver |
|---|---|
| 0x01, 0x40 | UC8179 |
| 0x02, 0x03, 0x41, 0x42, 0x67, 0x68, 0x69 | UC8279 |
| uniform 0x00/0xFF (no answer) | SSD1677 |

If a UltraChip chip answers but its ID is not in the table, use the UC8179 driver.

SSD1677 essentials: SW reset `0x12` then 10 ms; booster `0x0C = AE C7 C3 C0 80`;
driver output `0x01 = DF 01 02`; data entry `0x11 = 0x01`; RAM window `0x44/0x45`,
cursor `0x4E/0x4F`; write B/W RAM `0x24`. Full refresh `0x22=0xF7, 0x20`; fast
`0x22=0xFC, 0x20`; wait for BUSY low. Internal booster, no PMIC. SPI at 16 MHz is fine.

Native scan is landscape 800x480. We render portrait 480x800 and rotate in
`inkfall_core::display::Framebuffer::to_native`. The rotation direction has not
been checked on hardware yet.

## Touch — GT911 (I2C)

SDA 39, SCL 38, 400 kHz, address 0x5D. INT = **10**, RST = **4**.
**Power: GPIO1 HIGH and GPIO2 LOW** (GPIO2 is an active-low enable; without it
the chip is silent). Reset sequence: RST low with INT low, 2 ms; RST high, 8 ms;
INT to input; wait 60 ms. The chip self-loads its config, so we never upload one.
Status register 0x814E (bit 7 = ready, low nibble = count, **bit 4 = Home
key**). Points start at 0x8150, 8 bytes each, X-lo at byte 0. The digitizer is
portrait (X 0-480, Y 0-800), so swap XY relative to the native panel. Whether
the axes are mirrored is still unknown.

## Buttons (digital, active-low, internal pull-up)

| Button | GPIO |
|---|---|
| Left (prev) | 0 (**boot strap**: holding it during reset enters ROM download mode) |
| Right (next) | 7 |
| Power | 3 |
| Home | GT911 key bit, not a GPIO |

## microSD — SDMMC 1-bit (not SPI; SPI mode does not answer)

CLK 41, CMD 42, DAT0 40, slot 1, 40 MHz, internal pull-ups.
**GPIO5 = active-low power enable.** Before each mount attempt, pulse it HIGH
for 80 ms, then LOW for 120 ms. Then init the card and verify a real sector-0
read; on failure, retry the whole sequence. Leave GPIO5 LOW afterwards.

## Other I2C devices (same 39/38 bus)

- 0x51 — BM8563 RTC (PCF8563-compatible)
- 0x63 — CW2017 fuel gauge. Reports 0% until its 80-byte BATINFO profile
  (regs 0x10-0x5F) is loaded. SoC is reg 0x04; VCELL is regs 0x02/0x03.
- Charging status: GPIO21 input, HIGH = charging.

## Frontlight — two PWM channels, active-high

Cool/white = GPIO8, warm = GPIO9. The stock firmware uses 25 kHz at 10-bit
resolution.

## USB, flashing and recovery

- Native USB on GPIO19/20 (USB-Serial-JTAG + CDC). Do not touch these pins.
- **There is no USB-C socket.** Data and charging go through the magnetic pogo
  dongle; without the dongle the device does not enumerate.
- Partition table (stock, 16 MB): nvs 0x9000, otadata 0xE000,
  app0 0x10000 (0x7E0000), app1 0x7F0000 (0x7E0000), spiffs 0xFD0000,
  coredump 0xFE4000. Stock boots app1.
- **No vendor image exists to restore from.** Before the first flash, take a full
  16 MB dump (`espflash read-flash 0 0x1000000 backups/x4pro-stock.bin`) and keep
  copies in more than one place.
- If the device gets wedged, hold Left (GPIO0) while resetting. That enters ROM
  download mode, which cannot be bricked by application code.
