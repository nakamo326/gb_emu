"""Single source of truth for the Teensy 4.1 Handheld GB Emulator PCB.

Matches:
  - docs/pcb_design_spec.md
  - docs/teensy_gpio_pin_assignments.md
  - docs/real_cart_wiring.md
  - docs/teensy_button_wiring.md
"""

from dataclasses import dataclass, field
from typing import Dict, List, Optional, Tuple

BOARD_W = 80.0
BOARD_H = 100.0
CORNER_R = 3.0

# M2.5 mounting holes (2.7mm drill, 5.0mm courtyard/ring)
MOUNTING_HOLES: List[Tuple[str, float, float]] = [
    ("H1", 4.5, 4.5),
    ("H2", 75.5, 4.5),
    ("H3", 4.5, 52.0),
    ("H4", 75.5, 21.0),  # Clear of LCD (X<=69.73), J_CART (Y>=25.05), C6 (Y=13.0), and Teensy 4.1
    ("H5", 4.5, 95.5),
    ("H6", 75.5, 95.5),
]

POWER_NETS = {"GND", "VBUS", "VBAT", "V_SYS", "V_SW", "+5V", "+3V3"}
HIGH_CURRENT_NETS = {"VBUS", "VBAT", "V_SYS", "V_SW", "+5V", "TPS_SW", "SPK_P", "SPK_N"}


@dataclass
class Component:
    ref: str
    value: str
    footprint: str
    symbol: str
    lcsc: str
    pcba: bool  # True = JLCPCB bottom SMT PCBA, False = hand-solder / DNP
    layer: str  # "B.Cu" or "F.Cu"
    x: float
    y: float
    rot: float
    pins: Dict[str, str]  # pin_number (str) -> net_name ("" = NC)
    block: str  # schematic block name


def _sn74_common_pins() -> Dict[str, str]:
    pins: Dict[str, str] = {}
    for p in (31, 42):
        pins[str(p)] = "+3V3"
    for p in (7, 18):
        pins[str(p)] = "+5V"
    for p in (4, 10, 15, 21, 28, 34, 39, 45):
        pins[str(p)] = "GND"
    pins["48"] = "GND"  # 1/OE
    pins["25"] = "GND"  # 2/OE
    return pins


def build_components() -> List[Component]:
    comps: List[Component] = []

    # ------------------------------------------------------------------
    # 1. Teensy 4.1 MCU (Bottom THT socket, Micro-USB aligned to right edge X=80)
    # Top view (KiCad coords):
    #   Upper row (Y=57.5): R24 (pin 48, left) .. R1 (pin 25, right)
    #   Lower row (Y=72.74): L24 (pin 24, left) .. L1 (pin 1, right)
    # Center of 24x2 header: X=46.0 (pins span X=16.79..75.21), Y=65.12
    # ------------------------------------------------------------------
    teensy_pins = {
        # Left row L1..L24 (pin 1..24)
        "1": "GND",
        "2": "T_A0",
        "3": "T_A1",
        "4": "I2S_DATA",
        "5": "I2S_LRCLK",
        "6": "I2S_BCLK",
        "7": "T_A2",
        "8": "T_A3",
        "9": "T_A4",
        "10": "BL_PWM",
        "11": "LCD_DC",
        "12": "T_A5",
        "13": "LCD_MOSI",
        "14": "T_A6",
        "15": "+3V3",
        "16": "T_A7",
        "17": "T_A8",
        "18": "VBAT_ADC",
        "19": "BTN_SEL_DIR",
        "20": "BTN_SEL_ACT",
        "21": "BTN_IN0",
        "22": "BTN_IN1",
        "23": "BTN_IN2",
        "24": "BTN_IN3",
        # Right row R1..R24 (pin 25..48)
        "25": "+5V",
        "26": "GND",
        "27": "+3V3",
        "28": "T_D7",
        "29": "T_D6",
        "30": "T_A9",
        "31": "T_A10",
        "32": "T_A11",
        "33": "T_A12",
        "34": "T_D4",
        "35": "T_D5",
        "36": "T_D1",
        "37": "T_D0",
        "38": "LCD_SCK",
        "39": "GND",
        "40": "T_D3",
        "41": "T_D2",
        "42": "T_A13",
        "43": "T_A14",
        "44": "T_nRESET",
        "45": "T_nCS",
        "46": "T_nWR",
        "47": "T_nRD",
        "48": "T_A15",
    }
    comps.append(
        Component(
            ref="U_MCU",
            value="Teensy_4.1",
            footprint="Custom:Teensy41_Socket",
            symbol="Custom:Teensy41",
            lcsc="",
            pcba=False,
            layer="B.Cu",
            x=46.0,
            y=58.0,
            rot=0.0,
            pins=teensy_pins,
            block="MCU",
        )
    )

    # ------------------------------------------------------------------
    # 2. Level Shifters U1 (A0-A15) & U2 (D0-D7 + Ctrl) - SN74LVC16T245DGGR
    # Placed INSIDE Teensy 4.1 raised pin-socket belly (Y=58.0, 1.2mm tall vs 5.0-8.5mm socket clearance!)
    # rot=90: 5V B-side UP at Y=54.3 toward J_CART (Y=42.75), 3.3V A-side DOWN at Y=61.7 toward Teensy/RNs!
    # ------------------------------------------------------------------
    u1_pins = _sn74_common_pins()
    u1_pins["1"] = "+3V3"   # 1DIR (A->B)
    u1_pins["24"] = "+3V3"  # 2DIR (A->B)
    u1_map = [
        (47, 2, "A0"), (46, 3, "A1"), (44, 5, "A2"), (43, 6, "A3"),
        (41, 8, "A4"), (40, 9, "A5"), (38, 11, "A6"), (37, 12, "A7"),
        (36, 13, "A8"), (35, 14, "A9"), (33, 16, "A10"), (32, 17, "A11"),
        (30, 19, "A12"), (29, 20, "A13"), (27, 22, "A14"), (26, 23, "A15"),
    ]
    for pa, pb, sig in u1_map:
        u1_pins[str(pa)] = f"T_{sig}"
        u1_pins[str(pb)] = f"C_{sig}"
    comps.append(
        Component(
            ref="U1",
            value="SN74LVC16T245DGGR",
            footprint="Package_SO:TSSOP-48_6.1x12.5mm_P0.5mm",
            symbol="Custom:SN74LVC16T245",
            lcsc="C148170",
            pcba=True,
            layer="B.Cu",
            x=56.5,
            y=57.5,
            rot=90.0,
            pins=u1_pins,
            block="CART",
        )
    )

    u2_pins = _sn74_common_pins()
    u2_pins["1"] = "T_nRD"  # 1DIR tied to Teensy P34 (/RD)
    u2_pins["24"] = "+3V3"  # 2DIR (A->B)
    u2_dmap = [
        (47, 2, "D0"), (46, 3, "D1"), (44, 5, "D2"), (43, 6, "D3"),
        (41, 8, "D4"), (40, 9, "D5"), (38, 11, "D6"), (37, 12, "D7"),
        (36, 13, "nRD"), (35, 14, "nWR"), (33, 16, "nCS"), (32, 17, "nRESET"),
    ]
    for pa, pb, sig in u2_dmap:
        u2_pins[str(pa)] = f"T_{sig}"
        u2_pins[str(pb)] = f"C_{sig}"
    # Unused Bank 2 ch 5..8: A side -> GND, B side -> 47k pulldown
    for idx, (pa, pb) in enumerate([(30, 19), (29, 20), (27, 22), (26, 23)], start=5):
        u2_pins[str(pa)] = "GND"
        u2_pins[str(pb)] = f"U2_UN_B{idx}"
    comps.append(
        Component(
            ref="U2",
            value="SN74LVC16T245DGGR",
            footprint="Package_SO:TSSOP-48_6.1x12.5mm_P0.5mm",
            symbol="Custom:SN74LVC16T245",
            lcsc="C148170",
            pcba=True,
            layer="B.Cu",
            x=30.5,
            y=57.5,
            rot=90.0,
            pins=u2_pins,
            block="CART",
        )
    )

    # ------------------------------------------------------------------
    # 3. GBA SP (AGS-001/101) 32-pin SMD Cartridge Slot (accepts GB/GBC/GBA natively!)
    # Exact verified footprint from Gekkio/gekkio-kicad-libs:
    #   GameBoy_Cartridge_AGS_1x32-1MP_P1.50mm_Socket_Horizontal
    # Plan A mid-upper placement (X=44.0, Y=32.5): ~62% of cartridge tucked inside board (~25mm overhang),
    # ZERO components above Y=21mm in cartridge slide-in pocket, and 5.0mm clear corridor on left for J_LCD!
    # Back-view (B.Cu, rot=0): Pin 1 (VCC +5V) left .. Pin 32 (GND) right, pads at Y=42.75
    # ------------------------------------------------------------------
    cart_pins = {
        "1": "+5V",
        "2": "",          # CLK NC
        "3": "C_nWR",
        "4": "C_nRD",
        "5": "C_nCS",
        "6": "C_A0",
        "7": "C_A1",
        "8": "C_A2",
        "9": "C_A3",
        "10": "C_A4",
        "11": "C_A5",
        "12": "C_A6",
        "13": "C_A7",
        "14": "C_A8",
        "15": "C_A9",
        "16": "C_A10",
        "17": "C_A11",
        "18": "C_A12",
        "19": "C_A13",
        "20": "C_A14",
        "21": "C_A15",
        "22": "C_D0",
        "23": "C_D1",
        "24": "C_D2",
        "25": "C_D3",
        "26": "C_D4",
        "27": "C_D5",
        "28": "C_D6",
        "29": "C_D7",
        "30": "C_nRESET",
        "31": "",         # AUDIO_IN NC
        "32": "GND",
    }
    comps.append(
        Component(
            ref="J_CART",
            value="GBA_SP_Cart_Slot_32P_SMD",
            footprint="Gekkio:GameBoy_Cartridge_AGS_1x32-1MP_P1.50mm_Socket_Horizontal",
            symbol="Custom:GB_Cart_32P",
            lcsc="",
            pcba=False,
            layer="B.Cu",
            x=44.0,
            y=31.5,
            rot=0.0,
            pins=cart_pins,
            block="CART",
        )
    )

    # ------------------------------------------------------------------
    # 4. 47k Resistor Arrays x13 (4D03WGJ0473T5E, C12027) for Cart bus
    # Top row (Y=45.25, rot=0): 5V Cart side C_* between J_CART (Y=41.75) and U_MCU upper THT row (Y=50.38)
    # Bottom row (Y=70.5, rot=180): 3.3V Teensy side T_* right below U_MCU lower THT row (Y=65.62)
    # Pinout of 4x isolated array (0603x4): (1,8), (2,7), (3,6), (4,5)
    # ------------------------------------------------------------------
    rn_specs = [
        # Bottom row (Y=70.5, rot=180: Pin 1 left .. Pin 4 right, aligned straight below U2/U1 A-side pins!)
        ("RN9",  ["T_D0", "T_D1", "T_D2", "T_D3"], "+3V3", 25.0, 70.5, 180.0),
        ("RN10", ["T_D4", "T_D5", "T_D6", "T_D7"], "+3V3", 30.2, 70.5, 180.0),
        ("RN1",  ["T_A0", "T_A1", "T_A2", "T_A3"], "GND",  47.0, 70.5, 180.0),
        ("RN2",  ["T_A4", "T_A5", "T_A6", "T_A7"], "GND",  53.0, 70.5, 180.0),
        ("RN3",  ["T_A8", "T_A9", "T_A10", "T_A11"], "GND", 59.0, 70.5, 180.0),
        ("RN4",  ["T_A12", "T_A13", "T_A14", "T_A15"], "GND", 65.0, 70.5, 180.0),
        # Top row (Y=45.25, rot=0: Pin 4 left .. Pin 1 right, signals face DOWN toward U1/U2 inside Teensy belly)
        ("RN11", ["C_D3", "C_D2", "C_D1", "C_D0"], "+5V",  21.0, 45.25, 0.0),
        ("RN12", ["C_D7", "C_D6", "C_D5", "C_D4"], "+5V",  26.5, 45.25, 0.0),
        ("RN13", ["U2_UN_B8", "U2_UN_B7", "U2_UN_B6", "U2_UN_B5"], "GND", 40.5, 45.25, 0.0),
        ("RN5",  ["C_A3", "C_A2", "C_A1", "C_A0"], "GND",  47.0, 45.25, 0.0),
        ("RN6",  ["C_A7", "C_A6", "C_A5", "C_A4"], "GND",  53.0, 45.25, 0.0),
        ("RN7",  ["C_A11", "C_A10", "C_A9", "C_A8"], "GND", 59.0, 45.25, 0.0),
        ("RN8",  ["C_A15", "C_A14", "C_A13", "C_A12"], "GND", 65.0, 45.25, 0.0),
    ]
    for ref, sigs, rail, rx, ry, rot in rn_specs:
        rpins = {
            "1": sigs[0], "8": rail,
            "2": sigs[1], "7": rail,
            "3": sigs[2], "6": rail,
            "4": sigs[3], "5": rail,
        }
        comps.append(
            Component(
                ref=ref,
                value="47k",
                footprint="Resistor_SMD:R_Array_Convex_4x0603",
                symbol="Custom:R_Pack04",
                lcsc="C12027",
                pcba=True,
                layer="B.Cu",
                x=rx,
                y=ry,
                rot=rot,
                pins=rpins,
                block="CART",
            )
        )

    # Control line 10k pull-ups (R1-R4 Teensy side +3V3 at Y=70.5, R5-R8 Cart side +5V at Y=45.25)
    ctrl_res = [
        ("R1", "T_nRD",    "+3V3", 34.2, 70.5, 90.0),
        ("R2", "T_nWR",    "+3V3", 36.4, 70.5, 90.0),
        ("R3", "T_nCS",    "+3V3", 38.6, 70.5, 90.0),
        ("R4", "T_nRESET", "+3V3", 40.8, 70.5, 90.0),
        ("R5", "C_nRD",    "+5V",  30.5, 45.25, 270.0),
        ("R6", "C_nWR",    "+5V",  32.5, 45.25, 270.0),
        ("R7", "C_nCS",    "+5V",  34.5, 45.25, 270.0),
        ("R8", "C_nRESET", "+5V",  36.5, 45.25, 270.0),
    ]
    for ref, sig, rail, rx, ry, rrot in ctrl_res:
        comps.append(
            Component(
                ref=ref,
                value="10k",
                footprint="Resistor_SMD:R_0603_1608Metric",
                symbol="Custom:R",
                lcsc="C25804",
                pcba=True,
                layer="B.Cu",
                x=rx,
                y=ry,
                rot=rrot,
                pins={"1": sig, "2": rail},
                block="CART",
            )
        )

    # Decoupling caps for U1, U2 (inside Teensy belly) & J_CART (C6 THT at X=75.5, Y=13.0 outside LCD & Cart!)
    cart_caps = [
        ("C1", "100nF", "Capacitor_SMD:C_0603_1608Metric", "Custom:C", "C14663", True, "+3V3", "GND", 66.5, 60.0),
        ("C2", "100nF", "Capacitor_SMD:C_0603_1608Metric", "Custom:C", "C14663", True, "+5V", "GND", 66.5, 56.0),
        ("C3", "100nF", "Capacitor_SMD:C_0603_1608Metric", "Custom:C", "C14663", True, "+3V3", "GND", 41.5, 60.0),
        ("C4", "100nF", "Capacitor_SMD:C_0603_1608Metric", "Custom:C", "C14663", True, "+5V", "GND", 41.5, 56.0),
        ("C5", "100nF", "Capacitor_SMD:C_0603_1608Metric", "Custom:C", "C14663", True, "+5V", "GND", 71.5, 45.25),
        ("C6", "100uF", "Capacitor_THT:CP_Radial_D6.3mm_P2.50mm", "Custom:C_Pol", "", False, "+5V", "GND", 75.5, 13.0),
    ]
    for ref, val, fp, sym, lcsc, pcba, p1, p2, cx, cy in cart_caps:
        comps.append(
            Component(ref, val, fp, sym, lcsc, pcba, "B.Cu", cx, cy, 0.0, {"1": p1, "2": p2}, "CART")
        )

    # ------------------------------------------------------------------
    # 5. 2.4" IPS ST7789V Bare LCD 50-pin FPC Connector (ER-TFT024IPS-3)
    # Verified against official ER-TFT024IPS-3 Datasheet Rev1.0 p.6 Outline Drawing:
    #   Landscape panel (59.46 x 42.72mm) on F.Cu at X=10.27..69.73, Y=5.00..47.72
    #   50-pin FPC exits LEFT short edge (X=10.27), length 27.00mm, wraps 180 deg around left edge X=0 onto B.Cu!
    #   After 180 deg fold: CONDUCTOR faces away from B.Cu -> Top Contact (AFC07-S50ECC-00, C11098)
    #   Pin 1 at Y=41.25 (bottom) .. Pin 50 at Y=16.75 (top), cable enters from LEFT (-X) -> rot=270.0!
    # ------------------------------------------------------------------
    lcd_pins: Dict[str, str] = {
        "1": "+5V",       # LEDA
        "2": "LCD_LEDK1",
        "3": "LCD_LEDK2",
        "4": "LCD_LEDK3",
        "5": "LCD_LEDK4",
        "6": "GND",       # IM0=0
        "7": "+3V3",      # IM1=1
        "8": "+3V3",      # IM2=1
        "9": "+3V3",      # IM3=1 -> 4-wire SPI II
        "10": "LCD_RST",  # RC power-on reset to +3V3
    }
    for p in range(11, 33):  # VSYNC/HSYNC/DOTCLK/DE/DB17..DB0 unused -> GND
        lcd_pins[str(p)] = "GND"
    lcd_pins["33"] = ""           # SDO NC
    lcd_pins["34"] = "LCD_MOSI"   # SDI
    lcd_pins["35"] = "GND"        # RD unused -> GND
    lcd_pins["36"] = "LCD_DC"     # WRX (D/CX in 4-wire SPI)
    lcd_pins["37"] = "LCD_SCK"    # D/CX (SCL in 4-wire SPI)
    lcd_pins["38"] = "GND"        # CSX tied to GND
    lcd_pins["39"] = ""           # TE NC
    lcd_pins["40"] = "+3V3"       # VDDI
    lcd_pins["41"] = "+3V3"       # VDDI
    lcd_pins["42"] = "+3V3"       # VCI
    lcd_pins["43"] = "GND"
    for p in range(44, 48):       # Touch NC
        lcd_pins[str(p)] = ""
    for p in (48, 49, 50):
        lcd_pins[str(p)] = "GND"

    comps.append(
        Component(
            ref="J_LCD",
            value="AFC07-S50ECC-00",
            footprint="Connector_FFC-FPC:Hirose_FH12-50S-0.5SH_1x50-1MP_P0.50mm_Horizontal",
            symbol="Custom:ER_TFT024IPS_50P",
            lcsc="C11098",
            pcba=True,
            layer="B.Cu",
            x=7.5,
            y=29.0,
            rot=270.0,
            pins=lcd_pins,
            block="LCD",
        )
    )

    # LCD Backlight MOSFET + 4x 120R cathode ballast + gate resistors + RST RC + decoupling
    # Neatly placed in the left corridor (X=9.5..12.8) completely outside J_CART (X>=15.0) & Teensy (X>=15.5)
    for i in range(1, 5):
        comps.append(
            Component(
                ref=f"R_BL{i}",
                value="120R",
                footprint="Resistor_SMD:R_0603_1608Metric",
                symbol="Custom:R",
                lcsc="C22787",
                pcba=True,
                layer="B.Cu",
                x=12.5,
                y=42.0 + (i - 1) * 3.0,
                rot=90.0,
                pins={"1": f"LCD_LEDK{i}", "2": "LCD_BL_DRAIN"},
                block="LCD",
            )
        )
    comps.append(
        Component(
            ref="Q_BL",
            value="AO3400A",
            footprint="Package_TO_SOT_SMD:SOT-23",
            symbol="Custom:NMOS_SOT23",
            lcsc="C20917",
            pcba=True,
            layer="B.Cu",
            x=9.5,
            y=48.0,
            rot=0.0,
            pins={"1": "BL_PWM_G", "2": "GND", "3": "LCD_BL_DRAIN"},
            block="LCD",
        )
    )
    comps.append(
        Component("R_BLG", "100R", "Resistor_SMD:R_0603_1608Metric", "Custom:R", "C22775", True, "B.Cu", 9.5, 52.0, 0.0, {"1": "BL_PWM", "2": "BL_PWM_G"}, "LCD")
    )
    comps.append(
        Component("R_BLPD", "100k", "Resistor_SMD:R_0603_1608Metric", "Custom:R", "C25803", True, "B.Cu", 10.5, 55.0, 0.0, {"1": "BL_PWM_G", "2": "GND"}, "LCD")
    )
    comps.append(
        Component("R_LCDRST", "10k", "Resistor_SMD:R_0603_1608Metric", "Custom:R", "C25804", True, "B.Cu", 12.5, 35.0, 90.0, {"1": "+3V3", "2": "LCD_RST"}, "LCD")
    )
    comps.append(
        Component("C_LCDRST", "100nF", "Capacitor_SMD:C_0603_1608Metric", "Custom:C", "C14663", True, "B.Cu", 12.5, 38.5, 90.0, {"1": "LCD_RST", "2": "GND"}, "LCD")
    )
    comps.append(
        Component("C_LCD1", "100nF", "Capacitor_SMD:C_0603_1608Metric", "Custom:C", "C14663", True, "B.Cu", 12.5, 18.0, 90.0, {"1": "+3V3", "2": "GND"}, "LCD")
    )
    comps.append(
        Component("C_LCD2", "10uF", "Capacitor_SMD:C_0603_1608Metric", "Custom:C", "C19702", True, "B.Cu", 12.5, 21.5, 90.0, {"1": "+3V3", "2": "GND"}, "LCD")
    )

    # ------------------------------------------------------------------
    # 6. Audio (MAX98357A QFN-16 + Speaker JST-PH 2pin)
    # Placed on Bottom-Left below Teensy (X=16.0, Y=83.0)
    # ------------------------------------------------------------------
    max_pins = {
        "1": "I2S_DATA",
        "2": "",          # GAIN_SLOT floating = 9dB
        "3": "GND",
        "4": "AUD_SD",
        "5": "",
        "6": "",
        "7": "+5V",
        "8": "+5V",
        "9": "SPK_P",
        "10": "SPK_N",
        "11": "GND",
        "12": "",
        "13": "",
        "14": "I2S_LRCLK",
        "15": "GND",
        "16": "I2S_BCLK",
        "17": "GND",      # Exposed thermal pad
    }
    comps.append(
        Component(
            ref="U3",
            value="MAX98357AETE+T",
            footprint="Package_DFN_QFN:QFN-16-1EP_3x3mm_P0.5mm_EP1.45x1.45mm",
            symbol="Custom:MAX98357A",
            lcsc="C910544",
            pcba=True,
            layer="B.Cu",
            x=18.0,
            y=83.0,
            rot=0.0,
            pins=max_pins,
            block="AUDIO",
        )
    )
    comps.append(
        Component("R_SD", "1M", "Resistor_SMD:R_0603_1608Metric", "Custom:R", "C22935", True, "B.Cu", 18.0, 78.5, 0.0, {"1": "+5V", "2": "AUD_SD"}, "AUDIO")
    )
    comps.append(
        Component("C_AUD1", "100nF", "Capacitor_SMD:C_0603_1608Metric", "Custom:C", "C14663", True, "B.Cu", 22.5, 81.0, 90.0, {"1": "+5V", "2": "GND"}, "AUDIO")
    )
    comps.append(
        Component("C_AUD2", "10uF", "Capacitor_SMD:C_0603_1608Metric", "Custom:C", "C19702", True, "B.Cu", 22.5, 85.0, 90.0, {"1": "+5V", "2": "GND"}, "AUDIO")
    )
    comps.append(
        Component(
            ref="J_SPK",
            value="JST_PH_2P_SPK",
            footprint="Connector_JST:JST_PH_B2B-PH-K_1x02_P2.00mm_Vertical",
            symbol="Custom:Conn_01x02",
            lcsc="",
            pcba=False,
            layer="B.Cu",
            x=12.0,
            y=91.0,
            rot=0.0,
            pins={"1": "SPK_P", "2": "SPK_N"},
            block="AUDIO",
        )
    )

    # ------------------------------------------------------------------
    # 7. Power: USB-C + TP4056 + AO3401A Power Path + Slide Switch + TPS61023 5V Boost
    # Placed on Bottom lower zone (Y=78..97) & Left edge slide switch
    # ------------------------------------------------------------------
    usbc_pins = {
        "A1": "GND", "B12": "GND", "B1": "GND", "A12": "GND",
        "A4": "VBUS", "B9": "VBUS", "B4": "VBUS", "A9": "VBUS",
        "A5": "USB_CC1", "B5": "USB_CC2",
        "A6": "", "B6": "", "A7": "", "B7": "",
        "A8": "", "B8": "",
        "S1": "GND",
    }
    comps.append(
        Component(
            ref="J_USB",
            value="TYPE-C-31-M-12",
            footprint="Connector_USB:USB_C_Receptacle_HRO_TYPE-C-31-M-12",
            symbol="Custom:USB_C_16P",
            lcsc="C165948",
            pcba=True,
            layer="B.Cu",
            x=40.0,
            y=97.6,
            rot=0.0,
            pins=usbc_pins,
            block="POWER",
        )
    )
    comps.append(
        Component("R_CC1", "5.1k", "Resistor_SMD:R_0603_1608Metric", "Custom:R", "C23186", True, "B.Cu", 47.5, 93.0, 0.0, {"1": "USB_CC1", "2": "GND"}, "POWER")
    )
    comps.append(
        Component("R_CC2", "5.1k", "Resistor_SMD:R_0603_1608Metric", "Custom:R", "C23186", True, "B.Cu", 32.5, 93.0, 0.0, {"1": "USB_CC2", "2": "GND"}, "POWER")
    )
    comps.append(
        Component("C_VBUS1", "10uF", "Capacitor_SMD:C_0603_1608Metric", "Custom:C", "C19702", True, "B.Cu", 32.5, 90.0, 0.0, {"1": "VBUS", "2": "GND"}, "POWER")
    )
    comps.append(
        Component("C_VBUS2", "100nF", "Capacitor_SMD:C_0603_1608Metric", "Custom:C", "C14663", True, "B.Cu", 32.5, 87.5, 0.0, {"1": "VBUS", "2": "GND"}, "POWER")
    )

    # TP4056 Charger (ESOP-8)
    tp4056_pins = {
        "1": "GND",        # TEMP tied to GND (no NTC)
        "2": "CHG_PROG",
        "3": "GND",
        "4": "VBUS",
        "5": "VBAT",
        "6": "LED_FULL_K", # /STDBY
        "7": "LED_CHG_K",  # /CHRG
        "8": "VBUS",       # CE
        "9": "GND",        # EP
    }
    comps.append(
        Component(
            ref="U4",
            value="TP4056",
            footprint="Package_SO:SOIC-8-1EP_3.9x4.9mm_P1.27mm_EP2.29x3mm",
            symbol="Custom:TP4056",
            lcsc="C382139",
            pcba=True,
            layer="B.Cu",
            x=52.0,
            y=88.0,
            rot=180.0,
            pins=tp4056_pins,
            block="POWER",
        )
    )
    comps.append(
        Component("R_PROG", "2.0k", "Resistor_SMD:R_0603_1608Metric", "Custom:R", "C22975", True, "B.Cu", 47.5, 86.0, 90.0, {"1": "CHG_PROG", "2": "GND"}, "POWER")
    )
    comps.append(
        Component("C_BAT", "10uF", "Capacitor_SMD:C_0603_1608Metric", "Custom:C", "C19702", True, "B.Cu", 57.5, 88.0, 90.0, {"1": "VBAT", "2": "GND"}, "POWER")
    )
    comps.append(
        Component("R_LED1", "1k", "Resistor_SMD:R_0603_1608Metric", "Custom:R", "C21190", True, "B.Cu", 52.0, 94.5, 0.0, {"1": "VBUS", "2": "LED_CHG_A"}, "POWER")
    )
    comps.append(
        Component("R_LED2", "1k", "Resistor_SMD:R_0603_1608Metric", "Custom:R", "C21190", True, "B.Cu", 57.5, 94.5, 0.0, {"1": "VBUS", "2": "LED_FULL_A"}, "POWER")
    )
    comps.append(
        Component("LED1", "RED_CHG", "LED_SMD:LED_0603_1608Metric", "Custom:LED", "C2286", True, "B.Cu", 52.0, 97.0, 0.0, {"1": "LED_CHG_K", "2": "LED_CHG_A"}, "POWER")
    )
    comps.append(
        Component("LED2", "GRN_FULL", "LED_SMD:LED_0603_1608Metric", "Custom:LED", "C72043", True, "B.Cu", 57.5, 97.0, 0.0, {"1": "LED_FULL_K", "2": "LED_FULL_A"}, "POWER")
    )

    # Battery Connector (JST-PH 2pin, Pin 1 = VBAT +, Pin 2 = GND -)
    comps.append(
        Component(
            ref="J_BAT",
            value="JST_PH_2P_BAT",
            footprint="Connector_JST:JST_PH_B2B-PH-K_1x02_P2.00mm_Vertical",
            symbol="Custom:Conn_01x02",
            lcsc="",
            pcba=False,
            layer="B.Cu",
            x=68.0,
            y=91.0,
            rot=0.0,
            pins={"1": "VBAT", "2": "GND"},
            block="POWER",
        )
    )

    # Power-Path (Load Sharing): Q_PP (AO3401A) + D_BUS (SS34) + R_PP (100k)
    comps.append(
        Component(
            ref="Q_PP",
            value="AO3401A",
            footprint="Package_TO_SOT_SMD:SOT-23",
            symbol="Custom:PMOS_SOT23",
            lcsc="C15127",
            pcba=True,
            layer="B.Cu",
            x=44.0,
            y=83.0,
            rot=0.0,
            pins={"1": "VBUS", "2": "V_SYS", "3": "VBAT"},
            block="POWER",
        )
    )
    comps.append(
        Component("R_PP", "100k", "Resistor_SMD:R_0603_1608Metric", "Custom:R", "C25803", True, "B.Cu", 44.0, 88.5, 0.0, {"1": "VBUS", "2": "GND"}, "POWER")
    )
    comps.append(
        Component(
            ref="D_BUS",
            value="SS34",
            footprint="Diode_SMD:D_SMA",
            symbol="Custom:D_Schottky",
            lcsc="C142458",
            pcba=True,
            layer="B.Cu",
            x=37.0,
            y=85.0,
            rot=0.0,
            pins={"1": "V_SYS", "2": "VBUS"},  # 1=K, 2=A
            block="POWER",
        )
    )
    comps.append(
        Component("C_VSYS", "22uF", "Capacitor_SMD:C_0805_2012Metric", "Custom:C", "C45783", True, "B.Cu", 30.5, 85.0, 90.0, {"1": "V_SYS", "2": "GND"}, "POWER")
    )

    # Physical Power Slide Switch (C&K PCM12SMTR, C221841, Right-Angle SMD PCBA at Left Edge)
    # Drives AO3401A high-side load switch Q_SW (4.0A rated, 50mOhm) so only 37uA flows through the switch!
    comps.append(
        Component(
            ref="SW_PWR",
            value="PCM12SMTR",
            footprint="Button_Switch_SMD:SW_SPDT_PCM12",
            symbol="Custom:SW_SPDT",
            lcsc="C221841",
            pcba=True,
            layer="B.Cu",
            x=2.4,
            y=62.5,
            rot=270.0,
            pins={"1": "GND", "2": "PWR_SW_G", "3": "V_SYS"},
            block="POWER",
        )
    )
    comps.append(
        Component(
            ref="Q_SW",
            value="AO3401A",
            footprint="Package_TO_SOT_SMD:SOT-23",
            symbol="Custom:PMOS_SOT23",
            lcsc="C15127",
            pcba=True,
            layer="B.Cu",
            x=7.5,
            y=62.5,
            rot=0.0,
            pins={"1": "PWR_SW_G", "2": "V_SYS", "3": "V_SW"},
            block="POWER",
        )
    )
    comps.append(
        Component("R_SWPU", "100k", "Resistor_SMD:R_0603_1608Metric", "Custom:R", "C25803", True, "B.Cu", 7.5, 58.5, 0.0, {"1": "V_SYS", "2": "PWR_SW_G"}, "POWER")
    )

    # VBAT_ADC Divider (from V_SW -> zero leak when switch OFF)
    comps.append(
        Component("R_ADC1", "100k", "Resistor_SMD:R_0603_1608Metric", "Custom:R", "C25803", True, "B.Cu", 11.0, 68.0, 0.0, {"1": "V_SW", "2": "VBAT_ADC"}, "POWER")
    )
    comps.append(
        Component("R_ADC2", "100k", "Resistor_SMD:R_0603_1608Metric", "Custom:R", "C25803", True, "B.Cu", 11.0, 71.0, 0.0, {"1": "VBAT_ADC", "2": "GND"}, "POWER")
    )
    comps.append(
        Component("C_ADC", "100nF", "Capacitor_SMD:C_0603_1608Metric", "Custom:C", "C14663", True, "B.Cu", 11.0, 74.0, 0.0, {"1": "VBAT_ADC", "2": "GND"}, "POWER")
    )

    # 5V Synchronous Boost Converter (TPS61023DRLR, SOT-563, C919459)
    tps_pins = {
        "1": "TPS_FB",
        "2": "V_SW",   # EN tied to V_SW
        "3": "V_SW",   # VIN
        "4": "GND",
        "5": "TPS_SW",
        "6": "+5V",    # VOUT
    }
    comps.append(
        Component(
            ref="U5",
            value="TPS61023DRLR",
            footprint="Package_TO_SOT_SMD:SOT-563",
            symbol="Custom:TPS61023",
            lcsc="C919459",
            pcba=True,
            layer="B.Cu",
            x=64.0,
            y=80.0,
            rot=0.0,
            pins=tps_pins,
            block="POWER",
        )
    )
    comps.append(
        Component(
            ref="L1",
            value="1.0uH_7A",
            footprint="Inductor_SMD:L_5x5mm_P3.6mm",
            symbol="Custom:L",
            lcsc="C5127408",
            pcba=True,
            layer="B.Cu",
            x=57.0,
            y=80.0,
            rot=0.0,
            pins={"1": "V_SW", "2": "TPS_SW"},
            block="POWER",
        )
    )
    comps.append(
        Component("R_FB1", "75k", "Resistor_SMD:R_0603_1608Metric", "Custom:R", "C23244", True, "B.Cu", 70.0, 78.5, 0.0, {"1": "+5V", "2": "TPS_FB"}, "POWER")
    )
    comps.append(
        Component("R_FB2", "10k", "Resistor_SMD:R_0603_1608Metric", "Custom:R", "C25804", True, "B.Cu", 70.0, 81.5, 0.0, {"1": "TPS_FB", "2": "GND"}, "POWER")
    )
    comps.append(
        Component("C_IN1", "10uF", "Capacitor_SMD:C_0603_1608Metric", "Custom:C", "C19702", True, "B.Cu", 51.0, 79.0, 90.0, {"1": "V_SW", "2": "GND"}, "POWER")
    )
    comps.append(
        Component("C_IN2", "10uF", "Capacitor_SMD:C_0603_1608Metric", "Custom:C", "C19702", True, "B.Cu", 51.0, 82.0, 90.0, {"1": "V_SW", "2": "GND"}, "POWER")
    )
    comps.append(
        Component("C_OUT1", "22uF", "Capacitor_SMD:C_0805_2012Metric", "Custom:C", "C45783", True, "B.Cu", 74.5, 79.0, 90.0, {"1": "+5V", "2": "GND"}, "POWER")
    )
    comps.append(
        Component("C_OUT2", "22uF", "Capacitor_SMD:C_0805_2012Metric", "Custom:C", "C45783", True, "B.Cu", 74.5, 83.0, 90.0, {"1": "+5V", "2": "GND"}, "POWER")
    )
    comps.append(
        Component("C_OUT3", "100nF", "Capacitor_SMD:C_0603_1608Metric", "Custom:C", "C14663", True, "B.Cu", 74.5, 86.5, 90.0, {"1": "+5V", "2": "GND"}, "POWER")
    )

    # ------------------------------------------------------------------
    # 8. 2x4 Button Matrix (Top SMD soft tact switches + Bottom Schottky diodes)
    # Direction (SEL_DIR): Right(IN0), Left(IN1), Up(IN2), Down(IN3)
    # Action    (SEL_ACT): A(IN0),     B(IN1),    Sel(IN2), Start(IN3)
    # Diode orientation: Anode (pin 2) = IN line, Cathode (pin 1) = SW node -> SEL
    # ------------------------------------------------------------------
    btn_specs = [
        ("SW1", "RIGHT", "BTN_SEL_DIR", "BTN_IN0", "D1", 27.5, 77.5, 16.0, 74.5),
        ("SW2", "LEFT",  "BTN_SEL_DIR", "BTN_IN1", "D2", 12.5, 77.5, 20.5, 74.5),
        ("SW3", "UP",    "BTN_SEL_DIR", "BTN_IN2", "D3", 20.0, 70.5, 25.0, 74.5),
        ("SW4", "DOWN",  "BTN_SEL_DIR", "BTN_IN3", "D4", 20.0, 85.0, 29.5, 74.5),
        ("SW5", "A",     "BTN_SEL_ACT", "BTN_IN0", "D5", 66.5, 72.5, 34.0, 74.5),
        ("SW6", "B",     "BTN_SEL_ACT", "BTN_IN1", "D6", 54.5, 79.0, 38.5, 74.5),
        ("SW7", "SEL",   "BTN_SEL_ACT", "BTN_IN2", "D7", 33.5, 89.5, 43.0, 74.5),
        ("SW8", "START", "BTN_SEL_ACT", "BTN_IN3", "D8", 46.5, 89.5, 47.5, 74.5),
    ]
    for sw_ref, label, sel_net, in_net, d_ref, sx, sy, dx, dy in btn_specs:
        mid_net = f"BTN_MID_{label}"
        comps.append(
            Component(
                ref=sw_ref,
                value=f"SW_{label}",
                footprint="Button_Switch_SMD:SW_SPST_SKQG_WithoutStem",
                symbol="Custom:SW_Push",
                lcsc="",
                pcba=False,
                layer="F.Cu",
                x=sx,
                y=sy,
                rot=0.0,
                pins={"1": mid_net, "2": sel_net},
                block="BUTTONS",
            )
        )
        comps.append(
            Component(
                ref=d_ref,
                value="1N5819WS",
                footprint="Diode_SMD:D_SOD-323",
                symbol="Custom:D_Schottky",
                lcsc="C191023",
                pcba=True,
                layer="B.Cu",
                x=dx,
                y=dy,
                rot=90.0,
                pins={"1": mid_net, "2": in_net},  # 1=K (to SW->SEL), 2=A (IN line)
                block="BUTTONS",
            )
        )

    # ------------------------------------------------------------------
    # 9. M2.5 Mounting Holes (6x)
    # ------------------------------------------------------------------
    for href, hx, hy in MOUNTING_HOLES:
        comps.append(
            Component(
                ref=href,
                value="M2.5_Mount",
                footprint="MountingHole:MountingHole_2.7mm_M2.5",
                symbol="Custom:MountingHole",
                lcsc="",
                pcba=False,
                layer="F.Cu",
                x=hx,
                y=hy,
                rot=0.0,
                pins={},
                block="MECH",
            )
        )

    return comps


def collect_nets(comps: List[Component]) -> List[str]:
    nets = set()
    for c in comps:
        for net in c.pins.values():
            if net:
                nets.add(net)
    # Keep deterministic ordering with GND first, then power nets, then sorted signals
    ordered = []
    for p in ("GND", "+5V", "+3V3", "VBUS", "VBAT", "V_SYS", "V_SW"):
        if p in nets:
            ordered.append(p)
            nets.remove(p)
    ordered.extend(sorted(nets))
    return ordered
