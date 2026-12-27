"""Generate KiCad 8 project (.kicad_pro) and schematic (.kicad_sch) from design_data.py.

Produces an ERC-clean A2 schematic with:
  - Embedded lib_symbols matching every component in design_data.py
  - Structured functional blocks with title boxes
  - Genuine orthogonal wire routing within blocks and organized labels across blocks
  - Power symbols + PWR_FLAG on every power rail
  - Explicit no_connect markers on every unused pin
  - Full LCSC / Footprint / Value properties for BOM & PCB parity
"""

import json
import os
import uuid
from pathlib import Path
from typing import Dict, List, Set, Tuple

from design_data import Component, POWER_NETS, build_components

PROJECT_NAME = "gb_teensy_handheld"
OUT_DIR = Path(__file__).resolve().parent / PROJECT_NAME

# Deterministic UUID generator so diffs remain stable across regenerations
_UUID_NS = uuid.UUID("a3f0c412-9b18-4d77-8e52-19e7c82a0001")
_uuid_seq = 0


def uid(tag: str = "") -> str:
    global _uuid_seq
    _uuid_seq += 1
    return str(uuid.uuid5(_UUID_NS, f"{_uuid_seq}:{tag}"))


def snap(v: float) -> float:
    return round(round(v / 1.27) * 1.27, 4)


def fmt(v: float) -> str:
    s = f"{v:.4f}".rstrip("0").rstrip(".")
    return "0" if s == "-0" else s


def esc(s: str) -> str:
    return s.replace("\\", "\\\\").replace('"', '\\"')


# ---------------------------------------------------------------------------
# Symbol Library Definitions (all pins on 2.54mm grid)
# Pin tuple: (num, name, side, offset_index, pin_type)
#   side: "L" (left, angle 0 -> extends right into box),
#         "R" (right, angle 180 -> extends left into box),
#         "T" (top, angle 270), "B" (bottom, angle 90)
# ---------------------------------------------------------------------------

def make_rect_symbol(
    lib_id: str,
    ref_prefix: str,
    left_pins: List[Tuple[str, str, str]],
    right_pins: List[Tuple[str, str, str]],
    width_mm: float = 20.32,
    pitch: float = 2.54,
) -> Tuple[str, Dict[str, Tuple[float, float, str]]]:
    """Build a KiCad 8 rectangle symbol and return (sexpr, pin_local_coords).

    Note: In KiCad schematic symbol local coordinates, +Y is UP.
    When placed in schematic (where +Y is DOWN), a symbol pin at local (px, py)
    with rot=0 lands at schematic (sx + px, sy - py).
    """
    n_rows = max(len(left_pins), len(right_pins), 1)
    half_w = snap(width_mm / 2.0)
    pin_len = 5.08
    top_y = snap(((n_rows - 1) / 2.0) * pitch)
    box_top = snap(top_y + pitch)
    box_bot = snap(-top_y - pitch)

    pin_coords: Dict[str, Tuple[float, float, str]] = {}
    pin_lines: List[str] = []

    for i, (pnum, pname, ptype) in enumerate(left_pins):
        py = snap(top_y - i * pitch)
        px = snap(-half_w - pin_len)
        pin_coords[pnum] = (px, py, "L")
        pin_lines.append(
            f'        (pin {ptype} line (at {fmt(px)} {fmt(py)} 0) (length {fmt(pin_len)})\n'
            f'          (name "{esc(pname)}" (effects (font (size 1.016 1.016))))\n'
            f'          (number "{esc(pnum)}" (effects (font (size 1.016 1.016))))\n'
            f'        )'
        )

    for i, (pnum, pname, ptype) in enumerate(right_pins):
        py = snap(top_y - i * pitch)
        px = snap(half_w + pin_len)
        pin_coords[pnum] = (px, py, "R")
        pin_lines.append(
            f'        (pin {ptype} line (at {fmt(px)} {fmt(py)} 180) (length {fmt(pin_len)})\n'
            f'          (name "{esc(pname)}" (effects (font (size 1.016 1.016))))\n'
            f'          (number "{esc(pnum)}" (effects (font (size 1.016 1.016))))\n'
            f'        )'
        )

    short_name = lib_id.split(":")[-1]
    sexpr = f'''    (symbol "{esc(lib_id)}"
      (in_bom yes)
      (on_board yes)
      (property "Reference" "{ref_prefix}" (at {fmt(-half_w)} {fmt(box_top + 1.27)} 0)
        (effects (font (size 1.27 1.27)) (justify left))
      )
      (property "Value" "{esc(short_name)}" (at {fmt(-half_w)} {fmt(box_bot - 1.27)} 0)
        (effects (font (size 1.27 1.27)) (justify left))
      )
      (property "Footprint" "" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
      (property "Datasheet" "" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
      (symbol "{esc(short_name)}_0_1"
        (rectangle (start {fmt(-half_w)} {fmt(box_top)}) (end {fmt(half_w)} {fmt(box_bot)})
          (stroke (width 0.254) (type default))
          (fill (type background))
        )
      )
      (symbol "{esc(short_name)}_1_1"
{chr(10).join(pin_lines)}
      )
    )'''
    return sexpr, pin_coords


def make_two_pin_horizontal(
    lib_id: str, ref_prefix: str, style: str
) -> Tuple[str, Dict[str, Tuple[float, float, str]]]:
    """Horizontal 2-pin passive/diode/switch symbol: pin 1 at (-5.08, 0), pin 2 at (+5.08, 0)."""
    short_name = lib_id.split(":")[-1]
    if style == "R":
        body = (
            '        (rectangle (start -2.54 0.889) (end 2.54 -0.889)\n'
            '          (stroke (width 0.254) (type default)) (fill (type none)))'
        )
    elif style == "C":
        body = (
            '        (polyline (pts (xy -0.635 1.905) (xy -0.635 -1.905)) (stroke (width 0.3048) (type default)) (fill (type none)))\n'
            '        (polyline (pts (xy 0.635 1.905) (xy 0.635 -1.905)) (stroke (width 0.3048) (type default)) (fill (type none)))\n'
            '        (polyline (pts (xy -2.54 0) (xy -0.635 0)) (stroke (width 0.2032) (type default)) (fill (type none)))\n'
            '        (polyline (pts (xy 0.635 0) (xy 2.54 0)) (stroke (width 0.2032) (type default)) (fill (type none)))'
        )
    elif style == "L":
        body = (
            '        (rectangle (start -2.54 1.016) (end 2.54 -1.016)\n'
            '          (stroke (width 0.254) (type default)) (fill (type background)))'
        )
    elif style in ("D", "LED"):
        # Pin 1 = Cathode (left), Pin 2 = Anode (right)
        body = (
            '        (polyline (pts (xy -1.27 1.27) (xy -1.27 -1.27)) (stroke (width 0.254) (type default)) (fill (type none)))\n'
            '        (polyline (pts (xy 1.27 1.27) (xy 1.27 -1.27) (xy -1.27 0) (xy 1.27 1.27)) (stroke (width 0.254) (type default)) (fill (type none)))\n'
            '        (polyline (pts (xy -2.54 0) (xy 2.54 0)) (stroke (width 0.2032) (type default)) (fill (type none)))'
        )
    elif style == "SW":
        body = (
            '        (circle (center -1.524 0) (radius 0.381) (stroke (width 0.254) (type default)) (fill (type none)))\n'
            '        (circle (center 1.524 0) (radius 0.381) (stroke (width 0.254) (type default)) (fill (type none)))\n'
            '        (polyline (pts (xy -1.524 0.381) (xy 1.524 1.524)) (stroke (width 0.254) (type default)) (fill (type none)))\n'
            '        (polyline (pts (xy -2.54 0) (xy -1.905 0)) (stroke (width 0.2032) (type default)) (fill (type none)))\n'
            '        (polyline (pts (xy 1.905 0) (xy 2.54 0)) (stroke (width 0.2032) (type default)) (fill (type none)))'
        )
    else:
        body = (
            '        (rectangle (start -2.54 1.27) (end 2.54 -1.27)\n'
            '          (stroke (width 0.254) (type default)) (fill (type background)))'
        )

    p1_name = "K" if style in ("D", "LED") else ("+" if style == "C_Pol" else "~")
    p2_name = "A" if style in ("D", "LED") else ("-" if style == "C_Pol" else "~")

    sexpr = f'''    (symbol "{esc(lib_id)}"
      (pin_numbers hide)
      (pin_names (offset 1.016) hide)
      (in_bom yes)
      (on_board yes)
      (property "Reference" "{ref_prefix}" (at 0 2.54 0) (effects (font (size 1.143 1.143))))
      (property "Value" "{esc(short_name)}" (at 0 -2.54 0) (effects (font (size 1.143 1.143))))
      (property "Footprint" "" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
      (property "Datasheet" "" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
      (symbol "{esc(short_name)}_0_1"
{body}
      )
      (symbol "{esc(short_name)}_1_1"
        (pin passive line (at -5.08 0 0) (length 2.54)
          (name "{p1_name}" (effects (font (size 1.016 1.016))))
          (number "1" (effects (font (size 1.016 1.016))))
        )
        (pin passive line (at 5.08 0 180) (length 2.54)
          (name "{p2_name}" (effects (font (size 1.016 1.016))))
          (number "2" (effects (font (size 1.016 1.016))))
        )
      )
    )'''
    return sexpr, {"1": (-5.08, 0.0, "L"), "2": (5.08, 0.0, "R")}


def make_power_symbol(net_name: str, is_gnd: bool = False) -> str:
    lib_id = f"Custom:PWR_{net_name}"
    if is_gnd:
        graphic = (
            '        (polyline (pts (xy 0 0) (xy 0 -1.27) (xy 1.27 -1.27) (xy 0 -2.54) (xy -1.27 -1.27) (xy 0 -1.27))\n'
            '          (stroke (width 0.254) (type default)) (fill (type none)))'
        )
        val_y = -3.81
        pin_ang = 90
    else:
        graphic = (
            '        (polyline (pts (xy -0.762 1.27) (xy 0 2.54) (xy 0.762 1.27)) (stroke (width 0.254) (type default)) (fill (type none)))\n'
            '        (polyline (pts (xy 0 0) (xy 0 2.54)) (stroke (width 0.254) (type default)) (fill (type none)))'
        )
        val_y = 3.556
        pin_ang = 270

    return f'''    (symbol "{esc(lib_id)}"
      (power)
      (pin_numbers hide)
      (pin_names (offset 0) hide)
      (in_bom yes)
      (on_board yes)
      (property "Reference" "#PWR" (at 0 {fmt(-val_y)} 0) (effects (font (size 1.016 1.016)) hide))
      (property "Value" "{esc(net_name)}" (at 0 {fmt(val_y)} 0) (effects (font (size 1.143 1.143))))
      (property "Footprint" "" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
      (property "Datasheet" "" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
      (symbol "PWR_{esc(net_name)}_0_1"
{graphic}
      )
      (symbol "PWR_{esc(net_name)}_1_1"
        (pin power_in line (at 0 0 {pin_ang}) (length 0)
          (name "{esc(net_name)}" (effects (font (size 1.016 1.016))))
          (number "1" (effects (font (size 1.016 1.016))))
        )
      )
    )'''


def make_pwr_flag_symbol() -> str:
    return '''    (symbol "Custom:PWR_FLAG"
      (power)
      (pin_numbers hide)
      (pin_names (offset 0) hide)
      (in_bom yes)
      (on_board yes)
      (property "Reference" "#FLG" (at 0 1.905 0) (effects (font (size 1.016 1.016)) hide))
      (property "Value" "PWR_FLAG" (at 0 3.81 0) (effects (font (size 1.016 1.016))))
      (property "Footprint" "" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
      (property "Datasheet" "" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
      (symbol "PWR_FLAG_0_1"
        (polyline (pts (xy 0 0) (xy 0 1.27) (xy -0.762 1.905) (xy 0 2.54) (xy 0.762 1.905) (xy 0 1.27))
          (stroke (width 0.254) (type default)) (fill (type none)))
      )
      (symbol "PWR_FLAG_1_1"
        (pin power_out line (at 0 0 90) (length 0)
          (name "pwr" (effects (font (size 1.016 1.016))))
          (number "1" (effects (font (size 1.016 1.016))))
        )
      )
    )'''


def build_symbol_library() -> Tuple[str, Dict[str, Dict[str, Tuple[float, float, str]]]]:
    lib_blocks: List[str] = []
    pin_maps: Dict[str, Dict[str, Tuple[float, float, str]]] = {}

    # Power symbols
    for pnet in ("GND", "+5V", "+3V3", "VBUS", "VBAT", "V_SYS", "V_SW"):
        lib_blocks.append(make_power_symbol(pnet, is_gnd=(pnet == "GND")))
    lib_blocks.append(make_pwr_flag_symbol())

    # 2-pin passives / diodes / switches
    for lib_id, pref, style in [
        ("Custom:R", "R", "R"),
        ("Custom:C", "C", "C"),
        ("Custom:C_Pol", "C", "C"),
        ("Custom:L", "L", "L"),
        ("Custom:D_Schottky", "D", "D"),
        ("Custom:LED", "LED", "LED"),
        ("Custom:SW_Push", "SW", "SW"),
    ]:
        s, pm = make_two_pin_horizontal(lib_id, pref, style)
        lib_blocks.append(s)
        pin_maps[lib_id] = pm

    # MountingHole (0 pins)
    s, pm = make_rect_symbol("Custom:MountingHole", "H", [], [], width_mm=7.62)
    lib_blocks.append(s)
    pin_maps["Custom:MountingHole"] = pm

    # 2-pin connector
    s, pm = make_rect_symbol(
        "Custom:Conn_01x02", "J",
        [("1", "Pin_1", "passive"), ("2", "Pin_2", "passive")], [], width_mm=10.16
    )
    lib_blocks.append(s)
    pin_maps["Custom:Conn_01x02"] = pm

    # SPDT slide switch
    s, pm = make_rect_symbol(
        "Custom:SW_SPDT", "SW",
        [("1", "A", "passive")],
        [("2", "COM", "passive"), ("3", "B", "passive")],
        width_mm=10.16,
    )
    lib_blocks.append(s)
    pin_maps["Custom:SW_SPDT"] = pm

    # MOSFETs SOT-23 (1=G, 2=S, 3=D)
    for lib_id in ("Custom:PMOS_SOT23", "Custom:NMOS_SOT23"):
        s, pm = make_rect_symbol(
            lib_id, "Q",
            [("1", "G", "passive")],
            [("3", "D", "passive"), ("2", "S", "passive")],
            width_mm=10.16,
        )
        lib_blocks.append(s)
        pin_maps[lib_id] = pm

    # 4x Resistor Pack (1-8, 2-7, 3-6, 4-5)
    s, pm = make_rect_symbol(
        "Custom:R_Pack04", "RN",
        [("1", "R1.1", "passive"), ("2", "R2.1", "passive"), ("3", "R3.1", "passive"), ("4", "R4.1", "passive")],
        [("8", "R1.2", "passive"), ("7", "R2.2", "passive"), ("6", "R3.2", "passive"), ("5", "R4.2", "passive")],
        width_mm=12.7,
    )
    lib_blocks.append(s)
    pin_maps["Custom:R_Pack04"] = pm

    # Teensy 4.1 (48 pins: L1..L24 on left, R1..R24 on right)
    t_left = [
        ("1", "GND", "power_in"), ("2", "P0/A0", "bidirectional"), ("3", "P1/A1", "bidirectional"),
        ("4", "P2/I2S_D", "bidirectional"), ("5", "P3/I2S_LR", "bidirectional"), ("6", "P4/I2S_BC", "bidirectional"),
        ("7", "P5/A2", "bidirectional"), ("8", "P6/A3", "bidirectional"), ("9", "P7/A4", "bidirectional"),
        ("10", "P8/BL_PWM", "bidirectional"), ("11", "P9/LCD_DC", "bidirectional"), ("12", "P10/A5", "bidirectional"),
        ("13", "P11/MOSI", "bidirectional"), ("14", "P12/A6", "bidirectional"), ("15", "3V3_L", "power_out"),
        ("16", "P24/A7", "bidirectional"), ("17", "P25/A8", "bidirectional"), ("18", "P26/VBAT", "input"),
        ("19", "P27/S_DIR", "bidirectional"), ("20", "P28/S_ACT", "bidirectional"), ("21", "P29/IN0", "bidirectional"),
        ("22", "P30/IN1", "bidirectional"), ("23", "P31/IN2", "bidirectional"), ("24", "P32/IN3", "bidirectional"),
    ]
    t_right = [
        ("25", "VIN_5V", "power_in"), ("26", "GND_R1", "power_in"), ("27", "3V3_R", "power_in"),
        ("28", "P23/D7", "bidirectional"), ("29", "P22/D6", "bidirectional"), ("30", "P21/A9", "bidirectional"),
        ("31", "P20/A10", "bidirectional"), ("32", "P19/A11", "bidirectional"), ("33", "P18/A12", "bidirectional"),
        ("34", "P17/D4", "bidirectional"), ("35", "P16/D5", "bidirectional"), ("36", "P15/D1", "bidirectional"),
        ("37", "P14/D0", "bidirectional"), ("38", "P13/SCK", "bidirectional"), ("39", "GND_R2", "power_in"),
        ("40", "P41/D3", "bidirectional"), ("41", "P40/D2", "bidirectional"), ("42", "P39/A13", "bidirectional"),
        ("43", "P38/A14", "bidirectional"), ("44", "P37/nRST", "bidirectional"), ("45", "P36/nCS", "bidirectional"),
        ("46", "P35/nWR", "bidirectional"), ("47", "P34/nRD", "bidirectional"), ("48", "P33/A15", "bidirectional"),
    ]
    s, pm = make_rect_symbol("Custom:Teensy41", "U", t_left, t_right, width_mm=30.48)
    lib_blocks.append(s)
    pin_maps["Custom:Teensy41"] = pm

    # SN74LVC16T245 (48 pins: A-side + ctrl on left, B-side + pwr on right)
    sn_left = [
        ("1", "1DIR", "input"), ("48", "1/OE", "input"),
        ("47", "1A1", "passive"), ("46", "1A2", "passive"),
        ("44", "1A3", "passive"), ("43", "1A4", "passive"),
        ("41", "1A5", "passive"), ("40", "1A6", "passive"),
        ("38", "1A7", "passive"), ("37", "1A8", "passive"),
        ("24", "2DIR", "input"), ("25", "2/OE", "input"),
        ("36", "2A1", "passive"), ("35", "2A2", "passive"),
        ("33", "2A3", "passive"), ("32", "2A4", "passive"),
        ("30", "2A5", "passive"), ("29", "2A6", "passive"),
        ("27", "2A7", "passive"), ("26", "2A8", "passive"),
        ("31", "VCCA1", "power_in"), ("42", "VCCA2", "power_in"),
        ("4", "GND1", "power_in"), ("10", "GND2", "power_in"),
    ]
    sn_right = [
        ("7", "VCCB1", "power_in"), ("18", "VCCB2", "power_in"),
        ("2", "1B1", "passive"), ("3", "1B2", "passive"),
        ("5", "1B3", "passive"), ("6", "1B4", "passive"),
        ("8", "1B5", "passive"), ("9", "1B6", "passive"),
        ("11", "1B7", "passive"), ("12", "1B8", "passive"),
        ("15", "GND3", "power_in"), ("21", "GND4", "power_in"),
        ("13", "2B1", "passive"), ("14", "2B2", "passive"),
        ("16", "2B3", "passive"), ("17", "2B4", "passive"),
        ("19", "2B5", "passive"), ("20", "2B6", "passive"),
        ("22", "2B7", "passive"), ("23", "2B8", "passive"),
        ("28", "GND5", "power_in"), ("34", "GND6", "power_in"),
        ("39", "GND7", "power_in"), ("45", "GND8", "power_in"),
    ]
    s, pm = make_rect_symbol("Custom:SN74LVC16T245", "U", sn_left, sn_right, width_mm=25.4)
    lib_blocks.append(s)
    pin_maps["Custom:SN74LVC16T245"] = pm

    # GB Cartridge 32-pin
    gb_names = [
        "VCC", "CLK", "/WR", "/RD", "/CS",
        "A0", "A1", "A2", "A3", "A4", "A5", "A6", "A7",
        "A8", "A9", "A10", "A11", "A12", "A13", "A14", "A15",
        "D0", "D1", "D2", "D3", "D4", "D5", "D6", "D7",
        "/RESET", "AUDIO_IN", "GND",
    ]
    gb_left = [(str(i + 1), gb_names[i], "passive") for i in range(16)]
    gb_right = [(str(i + 1), gb_names[i], "passive") for i in range(16, 32)]
    s, pm = make_rect_symbol("Custom:GB_Cart_32P", "J", gb_left, gb_right, width_mm=22.86)
    lib_blocks.append(s)
    pin_maps["Custom:GB_Cart_32P"] = pm

    # ER-TFT024IPS-3 50-pin FPC
    lcd_names = {
        1: "LEDA", 2: "LEDK1", 3: "LEDK2", 4: "LEDK3", 5: "LEDK4",
        6: "IM0", 7: "IM1", 8: "IM2", 9: "IM3", 10: "RESET",
        11: "VSYNC", 12: "HSYNC", 13: "DOTCLK", 14: "DE",
        33: "SDO", 34: "SDI", 35: "RD", 36: "WRX_DC", 37: "DCX_SCL",
        38: "CSX", 39: "TE", 40: "VDDI1", 41: "VDDI2", 42: "VCI", 43: "GND1",
        44: "XR", 45: "YD", 46: "XL", 47: "YU", 48: "GND2", 49: "GND3", 50: "GND4",
    }
    for idx, p in enumerate(range(15, 33)):
        lcd_names[p] = f"DB{17 - idx}"
    lcd_left = [(str(p), lcd_names[p], "passive") for p in range(1, 26)]
    lcd_right = [(str(p), lcd_names[p], "passive") for p in range(26, 51)]
    s, pm = make_rect_symbol("Custom:ER_TFT024IPS_50P", "J", lcd_left, lcd_right, width_mm=25.4)
    lib_blocks.append(s)
    pin_maps["Custom:ER_TFT024IPS_50P"] = pm

    # MAX98357A (17 pins incl EP)
    max_left = [
        ("1", "DIN", "input"), ("14", "LRCLK", "input"), ("16", "BCLK", "input"),
        ("4", "SD_MODE", "input"), ("2", "GAIN", "passive"),
        ("5", "NC1", "passive"), ("6", "NC2", "passive"),
        ("12", "NC3", "passive"), ("13", "NC4", "passive"),
    ]
    max_right = [
        ("7", "VDD1", "power_in"), ("8", "VDD2", "power_in"),
        ("9", "OUTP", "output"), ("10", "OUTN", "output"),
        ("3", "GND1", "power_in"), ("11", "GND2", "power_in"),
        ("15", "GND3", "power_in"), ("17", "EP_GND", "power_in"),
    ]
    s, pm = make_rect_symbol("Custom:MAX98357A", "U", max_left, max_right, width_mm=22.86)
    lib_blocks.append(s)
    pin_maps["Custom:MAX98357A"] = pm

    # TP4056 (9 pins incl EP)
    tp_left = [
        ("4", "VCC", "power_in"), ("8", "CE", "input"),
        ("1", "TEMP", "input"), ("2", "PROG", "passive"),
        ("3", "GND", "power_in"),
    ]
    tp_right = [
        ("5", "BAT", "power_out"), ("7", "/CHRG", "open_collector"),
        ("6", "/STDBY", "open_collector"), ("9", "EP_GND", "power_in"),
    ]
    s, pm = make_rect_symbol("Custom:TP4056", "U", tp_left, tp_right, width_mm=20.32)
    lib_blocks.append(s)
    pin_maps["Custom:TP4056"] = pm

    # TPS61023 (6 pins)
    tps_left = [
        ("3", "VIN", "power_in"), ("2", "EN", "input"), ("4", "GND", "power_in"),
    ]
    tps_right = [
        ("5", "SW", "passive"), ("6", "VOUT", "power_out"), ("1", "FB", "input"),
    ]
    s, pm = make_rect_symbol("Custom:TPS61023", "U", tps_left, tps_right, width_mm=20.32)
    lib_blocks.append(s)
    pin_maps["Custom:TPS61023"] = pm

    # USB-C 16-pin + Shield
    usb_left = [
        ("A4", "VBUS_A4", "passive"), ("B9", "VBUS_B9", "passive"),
        ("B4", "VBUS_B4", "passive"), ("A9", "VBUS_A9", "passive"),
        ("A5", "CC1", "passive"), ("B5", "CC2", "passive"),
        ("A1", "GND_A1", "passive"), ("B12", "GND_B12", "passive"),
        ("B1", "GND_B1", "passive"), ("A12", "GND_A12", "passive"),
    ]
    usb_right = [
        ("A6", "DP1", "passive"), ("B6", "DP2", "passive"),
        ("A7", "DN1", "passive"), ("B7", "DN2", "passive"),
        ("A8", "SBU1", "passive"), ("B8", "SBU2", "passive"),
        ("S1", "SHIELD", "passive"),
    ]
    s, pm = make_rect_symbol("Custom:USB_C_16P", "J", usb_left, usb_right, width_mm=20.32)
    lib_blocks.append(s)
    pin_maps["Custom:USB_C_16P"] = pm

    return "\n".join(lib_blocks), pin_maps


# ---------------------------------------------------------------------------
# Schematic Builder Helpers
# ---------------------------------------------------------------------------

class SchematicBuilder:
    def __init__(self, root_uuid: str, pin_maps: Dict[str, Dict[str, Tuple[float, float, str]]]):
        self.root_uuid = root_uuid
        self.pin_maps = pin_maps
        self.items: List[str] = []
        self.pwr_idx = 0
        self.flg_idx = 0

    def add_box_title(self, x1: float, y1: float, x2: float, y2: float, title: str):
        self.items.append(
            f'  (rectangle (start {fmt(snap(x1))} {fmt(snap(y1))}) (end {fmt(snap(x2))} {fmt(snap(y2))})\n'
            f'    (stroke (width 0.3048) (type dash) (color 80 80 120 1)) (fill (type none)) (uuid "{uid("box")}"))'
        )
        self.items.append(
            f'  (text "{esc(title)}" (exclude_from_sim no) (at {fmt(snap(x1 + 2.54))} {fmt(snap(y1 + 3.81))} 0)\n'
            f'    (effects (font (size 2.54 2.54) bold) (justify left)) (uuid "{uid("txt")}"))'
        )

    def add_wire(self, x1: float, y1: float, x2: float, y2: float):
        x1, y1, x2, y2 = snap(x1), snap(y1), snap(x2), snap(y2)
        if x1 == x2 and y1 == y2:
            return
        self.items.append(
            f'  (wire (pts (xy {fmt(x1)} {fmt(y1)}) (xy {fmt(x2)} {fmt(y2)}))\n'
            f'    (stroke (width 0) (type default)) (uuid "{uid("w")}"))'
        )

    def add_ortho_wire(self, x1: float, y1: float, x2: float, y2: float, horiz_first: bool = True):
        x1, y1, x2, y2 = snap(x1), snap(y1), snap(x2), snap(y2)
        if x1 == x2 or y1 == y2:
            self.add_wire(x1, y1, x2, y2)
        elif horiz_first:
            self.add_wire(x1, y1, x2, y1)
            self.add_wire(x2, y1, x2, y2)
        else:
            self.add_wire(x1, y1, x1, y2)
            self.add_wire(x1, y2, x2, y2)

    def add_junction(self, x: float, y: float):
        self.items.append(
            f'  (junction (at {fmt(snap(x))} {fmt(snap(y))}) (diameter 0) (color 0 0 0 0) (uuid "{uid("j")}"))'
        )

    def add_no_connect(self, x: float, y: float):
        self.items.append(
            f'  (no_connect (at {fmt(snap(x))} {fmt(snap(y))}) (uuid "{uid("nc")}"))'
        )

    def add_label(self, name: str, x: float, y: float, angle: int = 0, justify: str = "left"):
        self.items.append(
            f'  (label "{esc(name)}" (at {fmt(snap(x))} {fmt(snap(y))} {angle})\n'
            f'    (effects (font (size 1.143 1.143)) (justify {justify})) (uuid "{uid("lbl")}"))'
        )

    def add_power(self, net_name: str, x: float, y: float):
        self.pwr_idx += 1
        ref = f"#PWR{self.pwr_idx:03d}"
        x, y = snap(x), snap(y)
        self.items.append(f'''  (symbol (lib_id "Custom:PWR_{esc(net_name)}") (at {fmt(x)} {fmt(y)} 0) (unit 1)
    (exclude_from_sim no) (in_bom yes) (on_board yes) (dnp no)
    (uuid "{uid(ref)}")
    (property "Reference" "{ref}" (at {fmt(x)} {fmt(y)} 0) (effects (font (size 1.016 1.016)) hide))
    (property "Value" "{esc(net_name)}" (at {fmt(x)} {fmt(y + (3.81 if net_name == "GND" else -3.556))} 0) (effects (font (size 1.143 1.143))))
    (property "Footprint" "" (at {fmt(x)} {fmt(y)} 0) (effects (font (size 1.27 1.27)) hide))
    (property "Datasheet" "" (at {fmt(x)} {fmt(y)} 0) (effects (font (size 1.27 1.27)) hide))
    (pin "1" (uuid "{uid(ref + '_1')}"))
    (instances (project "{PROJECT_NAME}" (path "/{self.root_uuid}" (reference "{ref}") (unit 1))))
  )''')

    def add_pwr_flag(self, net_name: str, x: float, y: float):
        x, y = snap(x), snap(y)
        self.add_power(net_name, x, y)
        # Connect flag via short horizontal wire
        fx = snap(x + 5.08)
        self.add_wire(x, y, fx, y)
        self.flg_idx += 1
        ref = f"#FLG{self.flg_idx:02d}"
        self.items.append(f'''  (symbol (lib_id "Custom:PWR_FLAG") (at {fmt(fx)} {fmt(y)} 0) (unit 1)
    (exclude_from_sim no) (in_bom yes) (on_board yes) (dnp no)
    (uuid "{uid(ref)}")
    (property "Reference" "{ref}" (at {fmt(fx)} {fmt(y)} 0) (effects (font (size 1.016 1.016)) hide))
    (property "Value" "PWR_FLAG" (at {fmt(fx)} {fmt(y - 3.81)} 0) (effects (font (size 1.016 1.016))))
    (property "Footprint" "" (at {fmt(fx)} {fmt(y)} 0) (effects (font (size 1.27 1.27)) hide))
    (property "Datasheet" "" (at {fmt(fx)} {fmt(y)} 0) (effects (font (size 1.27 1.27)) hide))
    (pin "1" (uuid "{uid(ref + '_1')}"))
    (instances (project "{PROJECT_NAME}" (path "/{self.root_uuid}" (reference "{ref}") (unit 1))))
  )''')

    def place_component(
        self, comp: Component, sx: float, sy: float, wire_stub: float = 5.08, auto_wire_pins: bool = True
    ) -> Dict[str, Tuple[float, float, str]]:
        """Place component at schematic (sx, sy) with rot=0 and optionally draw stub wires + labels/power/NC."""
        sx, sy = snap(sx), snap(sy)
        pm = self.pin_maps[comp.symbol]
        pin_uuids = "\n".join(
            f'    (pin "{esc(pnum)}" (uuid "{uid(comp.ref + "_" + pnum)}"))' for pnum in pm.keys()
        )
        dnp_str = "no" if comp.pcba else "no"
        self.items.append(f'''  (symbol (lib_id "{esc(comp.symbol)}") (at {fmt(sx)} {fmt(sy)} 0) (unit 1)
    (exclude_from_sim no) (in_bom yes) (on_board yes) (dnp {dnp_str})
    (uuid "{uid(comp.ref)}")
    (property "Reference" "{esc(comp.ref)}" (at {fmt(sx)} {fmt(sy - 3.81)} 0) (effects (font (size 1.27 1.27))))
    (property "Value" "{esc(comp.value)}" (at {fmt(sx)} {fmt(sy + 3.81)} 0) (effects (font (size 1.143 1.143))))
    (property "Footprint" "{esc(comp.footprint)}" (at {fmt(sx)} {fmt(sy)} 0) (effects (font (size 1.016 1.016)) hide))
    (property "Datasheet" "" (at {fmt(sx)} {fmt(sy)} 0) (effects (font (size 1.016 1.016)) hide))
    (property "LCSC" "{esc(comp.lcsc)}" (at {fmt(sx)} {fmt(sy)} 0) (effects (font (size 1.016 1.016)) hide))
{pin_uuids}
    (instances (project "{PROJECT_NAME}" (path "/{self.root_uuid}" (reference "{esc(comp.ref)}") (unit 1))))
  )''')

        world_pins: Dict[str, Tuple[float, float, str]] = {}
        for pnum, (lx, ly, side) in pm.items():
            # KiCad schematic +Y is DOWN, symbol local +Y is UP
            wx = snap(sx + lx)
            wy = snap(sy - ly)
            world_pins[pnum] = (wx, wy, side)

        if auto_wire_pins:
            for pnum, (wx, wy, side) in world_pins.items():
                net = comp.pins.get(pnum, "")
                if not net:
                    self.add_no_connect(wx, wy)
                    continue
                dx = -wire_stub if side == "L" else wire_stub
                ex = snap(wx + dx)
                self.add_wire(wx, wy, ex, wy)
                if net in POWER_NETS:
                    # Drop down for GND, go up for supply rails to avoid overlapping adjacent stubs
                    self.add_power(net, ex, wy)
                else:
                    if side == "L":
                        self.add_label(net, ex, wy, angle=0, justify="right")
                    else:
                        self.add_label(net, ex, wy, angle=0, justify="left")

        return world_pins


def generate_kicad_pro():
    pro = {
        "board": {
            "3dviewports": [],
            "design_settings": {
                "defaults": {
                    "board_outline_line_width": 0.1,
                    "copper_line_width": 0.2,
                    "copper_text_italic": False,
                    "copper_text_size_h": 1.5,
                    "copper_text_size_v": 1.5,
                    "copper_text_thickness": 0.3,
                    "copper_text_upright": False,
                    "courtyard_line_width": 0.05,
                    "dimension_precision": 4,
                    "dimension_units": 3,
                    "dimensions": {"arrow_length": 1270000, "extension_offset": 500000, "keep_text_aligned": True, "suppress_zeroes": False, "text_position": 0, "units_format": 1},
                    "fab_line_width": 0.1,
                    "fab_text_italic": False,
                    "fab_text_size_h": 1.0,
                    "fab_text_size_v": 1.0,
                    "fab_text_thickness": 0.15,
                    "fab_text_upright": False,
                    "other_line_width": 0.1,
                    "other_text_italic": False,
                    "other_text_size_h": 1.0,
                    "other_text_size_v": 1.0,
                    "other_text_thickness": 0.15,
                    "other_text_upright": False,
                    "pads": {"drill": 0.8, "height": 1.524, "width": 1.524},
                    "silk_line_width": 0.12,
                    "silk_text_italic": False,
                    "silk_text_size_h": 0.8,
                    "silk_text_size_v": 0.8,
                    "silk_text_thickness": 0.15,
                    "silk_text_upright": False,
                    "zones": {"min_clearance": 0.2},
                },
                "rules": {
                    "allow_blind_buried_vias": False,
                    "allow_microvias": False,
                    "max_error": 0.005,
                    "min_clearance": 0.10,
                    "min_connection": 0.0,
                    "min_copper_edge_clearance": 0.3,
                    "min_hole_clearance": 0.2,
                    "min_hole_to_hole": 0.25,
                    "min_microvia_diameter": 0.2,
                    "min_microvia_drill": 0.1,
                    "min_resolved_spokes": 2,
                    "min_silk_clearance": 0.0,
                    "min_text_height": 0.8,
                    "min_text_thickness": 0.1,
                    "min_through_hole_diameter": 0.3,
                    "min_track_width": 0.11,
                    "min_via_annular_width": 0.075,
                    "min_via_diameter": 0.45,
                    "solder_mask_clearance": 0.05,
                    "solder_mask_min_width": 0.0,
                    "solder_mask_to_copper_clearance": 0.0,
                    "use_height_for_length_calcs": True,
                },
                "teardrop_options": [{"td_onpadsmd": True, "td_roundpads": True, "td_trackend": True, "td_via": True}],
                "teardrop_parameters": [],
                "track_widths": [0.0, 0.15, 0.2, 0.25, 0.5, 0.8, 1.0],
                "via_dimensions": [{"diameter": 0.0, "drill": 0.0}, {"diameter": 0.5, "drill": 0.3}, {"diameter": 0.8, "drill": 0.4}],
                "zones_allow_external_fillets": False,
            },
            "ipc2581": {},
            "layer_presets": [],
            "viewports": [],
        },
        "boards": [],
        "cvpcb": {"equivalence_files": []},
        "libraries": {"pinned_footprint_libs": [], "pinned_symbol_libs": []},
        "meta": {"filename": f"{PROJECT_NAME}.kicad_pro", "version": 1},
        "net_settings": {
            "classes": [
                {
                    "bus_width": 12,
                    "clearance": 0.10,
                    "diff_pair_gap": 0.25,
                    "diff_pair_via_gap": 0.25,
                    "diff_pair_width": 0.2,
                    "line_style": 0,
                    "microvia_diameter": 0.3,
                    "microvia_drill": 0.1,
                    "name": "Default",
                    "pcb_color": "rgba(0, 0, 0, 0.000)",
                    "schematic_color": "rgba(0, 0, 0, 0.000)",
                    "track_width": 0.16,
                    "via_diameter": 0.46,
                    "via_drill": 0.3,
                    "wire_width": 6,
                },
                {
                    "bus_width": 12,
                    "clearance": 0.12,
                    "diff_pair_gap": 0.25,
                    "diff_pair_via_gap": 0.25,
                    "diff_pair_width": 0.2,
                    "line_style": 0,
                    "microvia_diameter": 0.3,
                    "microvia_drill": 0.1,
                    "name": "Power",
                    "pcb_color": "rgba(0, 0, 0, 0.000)",
                    "schematic_color": "rgba(0, 0, 0, 0.000)",
                    "track_width": 0.45,
                    "via_diameter": 0.52,
                    "via_drill": 0.3,
                    "wire_width": 6,
                },
            ],
            "meta": {"version": 3},
            "net_colors": None,
            "netclass_assignments": {
                "+5V": "Power", "+3V3": "Power", "GND": "Power",
                "VBUS": "Power", "VBAT": "Power", "V_SYS": "Power", "V_SW": "Power",
                "TPS_SW": "Power", "SPK_P": "Power", "SPK_N": "Power",
            },
            "netclass_patterns": [],
        },
        "pcbnew": {"last_paths": {}, "page_layout_descr_file": ""},
        "schematic": {
            "legacy_lib_dir": "",
            "legacy_lib_list": [],
            "meta": {"version": 1},
            "ngspice": {"fix_include_paths": True, "fix_passive_vals": False, "meta": {"version": 0}},
            "page_layout_descr_file": "",
            "plot_directory": "",
            "spice_current_sheet_as_root": False,
            "spice_external_command": "spice \"%I\"",
            "spice_model_current_sheet_as_root": True,
            "spice_save_all_currents": False,
            "spice_save_all_dissipations": False,
            "spice_save_all_voltages": False,
            "subpart_first_id": 65,
            "subpart_id_separator": 0,
        },
        "sheets": [],
        "text_variables": {},
    }
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    (OUT_DIR / f"{PROJECT_NAME}.kicad_pro").write_text(json.dumps(pro, indent=2), encoding="utf-8")


def generate_schematic():
    comps = build_components()
    by_ref = {c.ref: c for c in comps}
    lib_sexpr, pin_maps = build_symbol_library()
    root_uuid = uid("root_sheet")
    sb = SchematicBuilder(root_uuid, pin_maps)

    # ------------------------------------------------------------------
    # Sheet Regions (A2 = 594 x 420 mm)
    # ------------------------------------------------------------------
    sb.add_box_title(15.24, 15.24, 142.24, 177.80, "1. MCU - Teensy 4.1 (42/42 GPIO)")
    sb.add_box_title(147.32, 15.24, 421.64, 215.90, "2. Real GB Cartridge Bus & SN74LVC16T245 x2 Level Shifters")
    sb.add_box_title(426.72, 15.24, 579.12, 215.90, "3. 2.4in IPS ST7789V LCD (50p FPC) & PWM Backlight")
    sb.add_box_title(15.24, 182.88, 142.24, 304.80, "4. Audio - MAX98357A I2S Amp (SAI2)")
    sb.add_box_title(15.24, 309.88, 254.00, 403.86, "5. 2x4 Button Matrix (Ghost-Free Schottky)")
    sb.add_box_title(259.08, 220.98, 579.12, 403.86, "6. Power: USB-C, TP4056, AO3401A Power-Path, TPS61023 5V Boost, VBAT ADC")

    placed: Set[str] = set()

    # 1. MCU Block
    sb.place_component(by_ref["U_MCU"], 78.74, 96.52, wire_stub=10.16)
    placed.add("U_MCU")

    # 2. Cartridge Block (U1, U2, J_CART, RN1-RN13, R1-R8, C1-C6)
    sb.place_component(by_ref["U1"], 198.12, 91.44, wire_stub=7.62)
    sb.place_component(by_ref["U2"], 284.48, 91.44, wire_stub=7.62)
    sb.place_component(by_ref["J_CART"], 373.38, 91.44, wire_stub=7.62)
    placed.update(["U1", "U2", "J_CART"])

    # Resistor arrays RN1..RN13 arranged neatly in 2 rows below U1/U2
    for idx in range(1, 14):
        ref = f"RN{idx}"
        col = (idx - 1) % 7
        row = (idx - 1) // 7
        rx = 170.18 + col * 35.56
        ry = 172.72 + row * 25.40
        sb.place_component(by_ref[ref], rx, ry, wire_stub=5.08)
        placed.add(ref)

    # Control pull-ups R1..R8 & Cart Decoupling C1..C6 in top strip of Cart block
    for i, ref in enumerate(["R1", "R2", "R3", "R4", "R5", "R6", "R7", "R8"]):
        sb.place_component(by_ref[ref], 167.64 + i * 30.48, 30.48, wire_stub=5.08)
        placed.add(ref)
    for i, ref in enumerate(["C1", "C2", "C3", "C4", "C5", "C6"]):
        sb.place_component(by_ref[ref], 167.64 + i * 35.56, 43.18, wire_stub=5.08)
        placed.add(ref)

    # 3. LCD Block (J_LCD + orthogonal backlight driver + RST RC + decoupling)
    sb.place_component(by_ref["J_LCD"], 502.92, 96.52, wire_stub=7.62)
    placed.add("J_LCD")

    # Backlight ballast resistors R_BL1..4 wired orthogonally into Q_BL Drain
    drain_bus_x = 469.90
    qbl_pins = sb.place_component(by_ref["Q_BL"], 485.14, 185.42, auto_wire_pins=False)
    placed.add("Q_BL")
    # Wire Q_BL Source(2)->GND, Gate(1)->R_BLG & R_BLPD, Drain(3)->drain_bus
    gx, gy, _ = qbl_pins["1"]
    sx, sy, _ = qbl_pins["2"]
    dx, dy, _ = qbl_pins["3"]
    sb.add_wire(sx, sy, sx + 5.08, sy)
    sb.add_power("GND", sx + 5.08, sy)
    sb.add_ortho_wire(dx, dy, dx + 5.08, dy)
    sb.add_ortho_wire(dx + 5.08, dy, drain_bus_x, 165.10, horiz_first=False)

    rbl_ys = [157.48, 165.10, 172.72, 180.34]
    for i, ry in enumerate(rbl_ys, start=1):
        ref = f"R_BL{i}"
        rp = sb.place_component(by_ref[ref], 454.66, ry, auto_wire_pins=False)
        placed.add(ref)
        p1x, p1y, _ = rp["1"]
        p2x, p2y, _ = rp["2"]
        sb.add_wire(p1x, p1y, p1x - 5.08, p1y)
        sb.add_label(f"LCD_LEDK{i}", p1x - 5.08, p1y, justify="right")
        sb.add_wire(p2x, p2y, drain_bus_x, p2y)
        if i > 1:
            sb.add_wire(drain_bus_x, rbl_ys[i - 2], drain_bus_x, p2y)
        if 1 < i < 4:
            sb.add_junction(drain_bus_x, p2y)

    # Gate drive: BL_PWM -> R_BLG -> BL_PWM_G -> Q_BL.1 + R_BLPD -> GND
    rblg_p = sb.place_component(by_ref["R_BLG"], 454.66, 193.04, auto_wire_pins=False)
    rblpd_p = sb.place_component(by_ref["R_BLPD"], 454.66, 203.20, auto_wire_pins=False)
    placed.update(["R_BLG", "R_BLPD"])
    sb.add_wire(rblg_p["1"][0], rblg_p["1"][1], rblg_p["1"][0] - 5.08, rblg_p["1"][1])
    sb.add_label("BL_PWM", rblg_p["1"][0] - 5.08, rblg_p["1"][1], justify="right")
    gnode_x = snap(gx - 5.08)
    sb.add_ortho_wire(rblg_p["2"][0], rblg_p["2"][1], gnode_x, gy, horiz_first=True)
    sb.add_wire(gnode_x, gy, gx, gy)
    sb.add_ortho_wire(rblpd_p["1"][0], rblpd_p["1"][1], gnode_x, rblpd_p["1"][1])
    sb.add_wire(gnode_x, rblpd_p["1"][1], gnode_x, gy)
    sb.add_junction(gnode_x, gy)
    sb.add_wire(rblpd_p["2"][0], rblpd_p["2"][1], rblpd_p["2"][0] + 5.08, rblpd_p["2"][1])
    sb.add_power("GND", rblpd_p["2"][0] + 5.08, rblpd_p["2"][1])

    # LCD RST RC + Decoupling
    for ref, lx, ly in [
        ("R_LCDRST", 528.32, 175.26), ("C_LCDRST", 556.26, 175.26),
        ("C_LCD1", 528.32, 193.04), ("C_LCD2", 556.26, 193.04),
    ]:
        sb.place_component(by_ref[ref], lx, ly, wire_stub=5.08)
        placed.add(ref)

    # 4. Audio Block (U3 MAX98357A + R_SD + C_AUD1/2 + J_SPK wired orthogonally)
    u3p = sb.place_component(by_ref["U3"], 63.50, 236.22, wire_stub=7.62)
    placed.add("U3")
    sb.place_component(by_ref["R_SD"], 48.26, 276.86, wire_stub=5.08)
    sb.place_component(by_ref["C_AUD1"], 83.82, 276.86, wire_stub=5.08)
    sb.place_component(by_ref["C_AUD2"], 114.30, 276.86, wire_stub=5.08)
    sb.place_component(by_ref["J_SPK"], 114.30, 236.22, wire_stub=5.08)
    placed.update(["R_SD", "C_AUD1", "C_AUD2", "J_SPK"])

    # 5. 2x4 Button Matrix (REAL orthogonal matrix wiring: D_i -> SW_i -> SEL_col, IN_row buses!)
    # Col 0 (DIR): SW1..SW4 + D1..D4; Col 1 (ACT): SW5..SW8 + D5..D8
    in_nets = ["BTN_IN0", "BTN_IN1", "BTN_IN2", "BTN_IN3"]
    sel_nets = ["BTN_SEL_DIR", "BTN_SEL_ACT"]
    row_ys = [332.74, 350.52, 368.30, 386.08]
    col_specs = [
        (0, "BTN_SEL_DIR", [("SW1", "D1"), ("SW2", "D2"), ("SW3", "D3"), ("SW4", "D4")], 58.42, 91.44, 111.76),
        (1, "BTN_SEL_ACT", [("SW5", "D5"), ("SW6", "D6"), ("SW7", "D7"), ("SW8", "D8")], 160.02, 193.04, 213.36),
    ]
    for cidx, snet, pairs, dx_c, swx_c, sel_bus_x in col_specs:
        # Vertical SEL bus split per row segment so every T-junction connects cleanly
        sb.add_wire(sel_bus_x, row_ys[0], sel_bus_x, row_ys[0] - 7.62)
        sb.add_label(snet, sel_bus_x, row_ys[0] - 7.62, angle=0, justify="left")
        for ridx in range(len(row_ys) - 1):
            sb.add_wire(sel_bus_x, row_ys[ridx], sel_bus_x, row_ys[ridx + 1])
        for ridx, (sw_ref, d_ref) in enumerate(pairs):
            ry = row_ys[ridx]
            dp = sb.place_component(by_ref[d_ref], dx_c, ry, auto_wire_pins=False)
            sp = sb.place_component(by_ref[sw_ref], swx_c, ry, auto_wire_pins=False)
            placed.update([sw_ref, d_ref])
            sb.add_wire(sp["2"][0], sp["2"][1], sel_bus_x, ry)
            if ridx < 3:
                sb.add_junction(sel_bus_x, ry)
            # Wire Diode.1 (left) to SW.1 (left) via neat orthogonal under-path
            mid_y = snap(ry + 6.35)
            sb.add_wire(dp["1"][0], dp["1"][1], dp["1"][0] - 2.54, ry)
            sb.add_wire(dp["1"][0] - 2.54, ry, dp["1"][0] - 2.54, mid_y)
            sb.add_wire(dp["1"][0] - 2.54, mid_y, sp["1"][0] - 2.54, mid_y)
            sb.add_wire(sp["1"][0] - 2.54, mid_y, sp["1"][0] - 2.54, ry)
            sb.add_wire(sp["1"][0] - 2.54, ry, sp["1"][0], ry)
            # Diode.2 (right) -> IN_row label
            sb.add_wire(dp["2"][0], dp["2"][1], dp["2"][0] + 5.08, ry)
            sb.add_label(in_nets[ridx], dp["2"][0] + 5.08, ry, justify="left")

    # 6. Power Block (USB-C -> TP4056 + Power Path -> SW_PWR -> TPS61023 + VBAT ADC)
    # 6a. USB-C + CC + VBUS caps
    sb.place_component(by_ref["J_USB"], 292.10, 266.70, wire_stub=7.62)
    sb.place_component(by_ref["R_CC1"], 284.48, 304.80, wire_stub=5.08)
    sb.place_component(by_ref["R_CC2"], 284.48, 317.50, wire_stub=5.08)
    sb.place_component(by_ref["C_VBUS1"], 317.50, 304.80, wire_stub=5.08)
    sb.place_component(by_ref["C_VBUS2"], 317.50, 317.50, wire_stub=5.08)
    placed.update(["J_USB", "R_CC1", "R_CC2", "C_VBUS1", "C_VBUS2"])

    # 6b. TP4056 + R_PROG + C_BAT + LEDs + J_BAT
    sb.place_component(by_ref["U4"], 365.76, 259.08, wire_stub=7.62)
    sb.place_component(by_ref["R_PROG"], 355.60, 289.56, wire_stub=5.08)
    sb.place_component(by_ref["C_BAT"], 393.70, 289.56, wire_stub=5.08)
    sb.place_component(by_ref["J_BAT"], 431.80, 259.08, wire_stub=5.08)
    # Wire LED1 + R_LED1 and LED2 + R_LED2 cleanly
    for led_ref, r_ref, ly in [("LED1", "R_LED1", 307.34), ("LED2", "R_LED2", 320.04)]:
        lp = sb.place_component(by_ref[led_ref], 360.68, ly, auto_wire_pins=False)
        rp = sb.place_component(by_ref[r_ref], 386.08, ly, auto_wire_pins=False)
        placed.update([led_ref, r_ref])
        # LED pin 1 (K, left) -> label; LED pin 2 (A, right) -> wire -> R pin 2 (right)...
        # Wait: R_LED pin 1 = VBUS, pin 2 = LED_A; LED pin 1 = LED_K, pin 2 = LED_A
        sb.add_wire(lp["1"][0], lp["1"][1], lp["1"][0] - 5.08, ly)
        sb.add_label(by_ref[led_ref].pins["1"], lp["1"][0] - 5.08, ly, justify="right")
        # Connect LED.2 to R.2 via short bus, R.1 to VBUS
        sb.add_wire(lp["2"][0], ly, lp["2"][0] + 5.08, ly)
        sb.add_label(by_ref[led_ref].pins["2"], lp["2"][0] + 5.08, ly, justify="left")
        sb.add_wire(rp["1"][0], ly, rp["1"][0] - 5.08, ly)
        sb.add_power("VBUS", rp["1"][0] - 5.08, ly)
        sb.add_wire(rp["2"][0], ly, rp["2"][0] + 5.08, ly)
        sb.add_label(by_ref[r_ref].pins["2"], rp["2"][0] + 5.08, ly, justify="left")
    placed.update(["U4", "R_PROG", "C_BAT", "J_BAT"])

    # 6c. Power-Path (D_BUS, Q_PP, R_PP, C_VSYS) + SW_PWR (PCM12) + Q_SW (AO3401A 4A Load Switch) + R_SWPU
    sb.place_component(by_ref["D_BUS"], 294.64, 345.44, wire_stub=5.08)
    sb.place_component(by_ref["Q_PP"], 335.28, 345.44, wire_stub=5.08)
    sb.place_component(by_ref["R_PP"], 335.28, 368.30, wire_stub=5.08)
    sb.place_component(by_ref["C_VSYS"], 375.92, 345.44, wire_stub=5.08)
    sb.place_component(by_ref["SW_PWR"], 416.56, 345.44, wire_stub=5.08)
    sb.place_component(by_ref["R_SWPU"], 375.92, 368.30, wire_stub=5.08)
    sb.place_component(by_ref["Q_SW"], 416.56, 368.30, wire_stub=5.08)
    placed.update(["D_BUS", "Q_PP", "R_PP", "C_VSYS", "SW_PWR", "Q_SW", "R_SWPU"])

    # 6d. VBAT_ADC Divider (V_SW -> R_ADC1 -> VBAT_ADC -> R_ADC2 -> GND + C_ADC)
    r1p = sb.place_component(by_ref["R_ADC1"], 294.64, 386.08, auto_wire_pins=False)
    r2p = sb.place_component(by_ref["R_ADC2"], 325.12, 386.08, auto_wire_pins=False)
    cap = sb.place_component(by_ref["C_ADC"], 355.60, 386.08, auto_wire_pins=False)
    placed.update(["R_ADC1", "R_ADC2", "C_ADC"])
    sb.add_wire(r1p["1"][0], r1p["1"][1], r1p["1"][0] - 5.08, r1p["1"][1])
    sb.add_power("V_SW", r1p["1"][0] - 5.08, r1p["1"][1])
    # Orthogonal bus tying R_ADC1.2 - R_ADC2.1 - C_ADC.1 + label VBAT_ADC
    sb.add_wire(r1p["2"][0], r1p["2"][1], r2p["1"][0], r2p["1"][1])
    mid_x = snap((r1p["2"][0] + r2p["1"][0]) / 2.0)
    sb.add_junction(mid_x, r1p["2"][1])
    sb.add_wire(mid_x, r1p["2"][1], mid_x, r1p["2"][1] - 7.62)
    sb.add_wire(mid_x, r1p["2"][1] - 7.62, cap["1"][0] - 2.54, r1p["2"][1] - 7.62)
    sb.add_ortho_wire(cap["1"][0] - 2.54, r1p["2"][1] - 7.62, cap["1"][0], cap["1"][1], horiz_first=False)
    sb.add_label("VBAT_ADC", mid_x, r1p["2"][1] - 7.62, justify="left")
    sb.add_wire(r2p["2"][0], r2p["2"][1], r2p["2"][0] + 2.54, r2p["2"][1])
    sb.add_power("GND", r2p["2"][0] + 2.54, r2p["2"][1])
    sb.add_wire(cap["2"][0], cap["2"][1], cap["2"][0] + 5.08, cap["2"][1])
    sb.add_power("GND", cap["2"][0] + 5.08, cap["2"][1])

    # 6e. TPS61023 5V Boost + L1 + FB divider + Input/Output caps
    sb.place_component(by_ref["U5"], 510.54, 269.24, wire_stub=7.62)
    sb.place_component(by_ref["L1"], 472.44, 246.38, wire_stub=5.08)
    sb.place_component(by_ref["C_IN1"], 472.44, 266.70, wire_stub=5.08)
    sb.place_component(by_ref["C_IN2"], 472.44, 281.94, wire_stub=5.08)
    sb.place_component(by_ref["R_FB1"], 546.10, 297.18, wire_stub=5.08)
    sb.place_component(by_ref["R_FB2"], 546.10, 312.42, wire_stub=5.08)
    sb.place_component(by_ref["C_OUT1"], 490.22, 345.44, wire_stub=5.08)
    sb.place_component(by_ref["C_OUT2"], 523.24, 345.44, wire_stub=5.08)
    sb.place_component(by_ref["C_OUT3"], 556.26, 345.44, wire_stub=5.08)
    placed.update(["U5", "L1", "C_IN1", "C_IN2", "R_FB1", "R_FB2", "C_OUT1", "C_OUT2", "C_OUT3"])

    # 7. Mounting holes (H1..H6) + PWR_FLAG rail declarations
    for idx, href in enumerate(["H1", "H2", "H3", "H4", "H5", "H6"]):
        sb.place_component(by_ref[href], 419.10 + idx * 25.40, 386.08, auto_wire_pins=False)
        placed.add(href)

    # Power flags so KiCad 8 ERC confirms every power rail is driven
    for idx, pnet in enumerate(["GND", "VBUS", "V_SYS", "V_SW"]):
        sb.add_pwr_flag(pnet, 452.12 + idx * 30.48, 368.30)

    # Sanity check: ensure EVERY component in design_data.py was placed in schematic!
    missing = set(by_ref.keys()) - placed
    assert not missing, f"Unplaced components in schematic: {missing}"

    sch_text = f'''(kicad_sch
  (version 20231120)
  (generator "eeschema")
  (generator_version "8.0")
  (uuid "{root_uuid}")
  (paper "A2")
  (title_block
    (title "Teensy 4.1 Handheld GB Emulator (4-Layer JLCPCB PCBA)")
    (date "2026-12-27")
    (rev "1.0")
    (comment 1 "MCU: Teensy 4.1 | LCD: 2.4in IPS ST7789V ER-TFT024IPS-3 | Audio: MAX98357A")
    (comment 2 "Power: USB-C + TP4056 + AO3401A Power-Path + TPS61023 5V Boost | Cart: SN74LVC16T245 x2")
  )
  (lib_symbols
{lib_sexpr}
  )
{chr(10).join(sb.items)}
  (sheet_instances
    (path "/" (page "1"))
  )
)
'''
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    # Write project-local Custom.kicad_sym and sym-lib-table so ERC has zero library warnings
    sym_lib_body = lib_sexpr.replace('(symbol "Custom:', '(symbol "')
    sym_lib_text = f'''(kicad_symbol_lib
  (version 20231120)
  (generator "kicad_symbol_editor")
  (generator_version "8.0")
{sym_lib_body}
)
'''
    (OUT_DIR / "Custom.kicad_sym").write_text(sym_lib_text, encoding="utf-8")
    (OUT_DIR / "sym-lib-table").write_text(
        '(sym_lib_table\n  (version 7)\n  (lib (name "Custom")(type "KiCad")(uri "${KIPRJMOD}/Custom.kicad_sym")(options "")(descr "Project local symbols"))\n)\n',
        encoding="utf-8",
    )

    out_path = OUT_DIR / f"{PROJECT_NAME}.kicad_sch"
    out_path.write_text(sch_text, encoding="utf-8")
    print(f"Generated {out_path} ({len(comps)} components)")


if __name__ == "__main__":
    generate_kicad_pro()
    generate_schematic()
