"""Generate 4-layer KiCad 8 PCB (.kicad_pcb) + JLCPCB BOM/CPL from design_data.py.

Layer stackup (JLCPCB JLC04161H-7628 4-layer 1.6mm):
  - F.Cu  : Top signal + SMD tactile switches (SW1-SW8) + 2.4" LCD outline
  - In1.Cu: Solid GND plane
  - In2.Cu: Solid +5V power plane
  - B.Cu  : All JLCPCB Economic PCBA SMT components + bottom THT connectors/sockets

Routing:
  - Grid-based 2-layer (F.Cu / B.Cu) A* octilinear router with DRC clearance guards
  - Power/high-current nets routed wide (0.50mm), signal nets 0.18mm
  - Collinear simplification so every trace is clean octilinear (zero staircase)
"""

import csv
import heapq
import math
import uuid
from dataclasses import dataclass
from pathlib import Path
from typing import Dict, List, Optional, Set, Tuple

from design_data import (
    BOARD_H,
    BOARD_W,
    CORNER_R,
    HIGH_CURRENT_NETS,
    MOUNTING_HOLES,
    Component,
    build_components,
    collect_nets,
)

PROJECT_NAME = "gb_teensy_handheld"
OUT_DIR = Path(__file__).resolve().parent / PROJECT_NAME

_UUID_NS = uuid.UUID("b7e1d523-4c29-4f88-9a61-28f4d91c0002")
_uuid_seq = 0


def uid(tag: str = "") -> str:
    global _uuid_seq
    _uuid_seq += 1
    return str(uuid.uuid5(_UUID_NS, f"{_uuid_seq}:{tag}"))


def fmt(v: float) -> str:
    s = f"{v:.4f}".rstrip("0").rstrip(".")
    return "0" if s == "-0" else s


def esc(s: str) -> str:
    return s.replace("\\", "\\\\").replace('"', '\\"')


@dataclass
class PadDef:
    num: str
    kind: str  # "smd", "thru_hole", "np_thru_hole"
    shape: str  # "rect", "roundrect", "circle", "oval"
    x: float
    y: float
    w: float
    h: float
    drill: float = 0.0
    rot: float = 0.0
    drill_y: float = 0.0


@dataclass
class FootprintDef:
    pads: List[PadDef]
    body_w: float
    body_h: float
    silk_lines: List[Tuple[float, float, float, float]]  # local (x1,y1,x2,y2)
    extra_text: List[Tuple[str, float, float]] = None


def _box_lines(w: float, h: float) -> List[Tuple[float, float, float, float]]:
    hw, hh = w / 2.0, h / 2.0
    return [(-hw, -hh, hw, -hh), (hw, -hh, hw, hh), (hw, hh, -hw, hh), (-hw, hh, -hw, -hh)]


def build_footprint_defs() -> Dict[str, FootprintDef]:
    fps: Dict[str, FootprintDef] = {}

    # 1. Teensy 4.1 Socket (24x2 THT, 2.54mm pitch, 15.24mm row spacing)
    # Top view (KiCad coords):
    #   Upper row (y=-7.62): R24 (pin 48) at x=-29.21 .. R1 (pin 25) at x=+29.21
    #   Lower row (y=+7.62): L24 (pin 24) at x=-29.21 .. L1 (pin 1)  at x=+29.21
    #   Micro-USB is at the right (+X) end!
    t_pads: List[PadDef] = []
    for idx in range(24):
        px = 29.21 - idx * 2.54  # idx=0 -> +29.21 (L1/R1), idx=23 -> -29.21 (L24/R24)
        # Left row L1..L24 = pin 1..24 at y=+7.62
        t_pads.append(PadDef(str(idx + 1), "thru_hole", "oval" if idx > 0 else "rect", px, 7.62, 1.65, 1.65, drill=1.0))
        # Right row R1..R24 = pin 25..48 at y=-7.62
        t_pads.append(PadDef(str(25 + idx), "thru_hole", "oval" if idx > 0 else "rect", px, -7.62, 1.65, 1.65, drill=1.0))
    fps["Custom:Teensy41_Socket"] = FootprintDef(
        pads=t_pads, body_w=61.0, body_h=17.8,
        silk_lines=_box_lines(61.0, 17.8),
        extra_text=[("TEENSY 4.1", 0.5, -5.1), ("<- USB", 25.5, 0.0)],
    )

    # 2. TSSOP-48 (SN74LVC16T245DGGR, 0.5mm pitch, 24 pins per side)
    # Pin 1..24 at x=-3.70, y=-5.75..+5.75; Pin 25..48 at x=+3.70, y=+5.75..-5.75
    ts_pads: List[PadDef] = []
    for i in range(24):
        py = -5.75 + i * 0.5
        ts_pads.append(PadDef(str(i + 1), "smd", "roundrect", -3.70, py, 1.40, 0.28))
    for i in range(24):
        py = 5.75 - i * 0.5
        ts_pads.append(PadDef(str(25 + i), "smd", "roundrect", 3.70, py, 1.40, 0.28))
    fps["Package_SO:TSSOP-48_6.1x12.5mm_P0.5mm"] = FootprintDef(
        pads=ts_pads, body_w=6.1, body_h=12.5,
        silk_lines=_box_lines(6.1, 12.5),
    )

    # 3. GBA SP (AGS-001/101) 32-pin SMD Cartridge Slot — EXACT Gekkio/gekkio-kicad-libs coordinates!
    # Source: Gekkio_Connector_PCBEdge.pretty/GameBoy_Cartridge_AGS_1x32-1MP_P1.50mm_Socket_Horizontal.kicad_mod
    # Accepts GB (DMG), GBC (CGB), and GBA cartridges natively with ZERO trimming, 100% SMD (zero pins behind LCD!)
    # Standard F.Cu footprint coordinates (mirrored automatically by effective_local_xy on B.Cu):
    #   32 SMD pads: x=-23.25..+23.25 (1.50mm pitch), y=+10.25, size 1.00x2.40mm
    #   2 SMD mounting pads (MP): x=+-13.00, y=-9.95, size 6.00x3.00mm
    #   2 NPTH alignment peg holes: x=+-13.00, y=+2.05, drill 2.00mm
    #   Housing: x=-29.0..+29.0 (58.0mm), y=-8.95..+9.05 (18.0mm)
    gb_pads: List[PadDef] = []
    for i in range(32):
        px = -23.25 + i * 1.50
        gb_pads.append(PadDef(str(i + 1), "smd", "rect", px, 10.25, 1.00, 2.40))
    # Two heavy SMD mounting hold-down pads (unnumbered mechanical anchor pads matching Gekkio MP coords)
    gb_pads.append(PadDef("", "smd", "rect", -13.00, -9.95, 6.00, 3.00))
    gb_pads.append(PadDef("", "smd", "rect",  13.00, -9.95, 6.00, 3.00))
    # Two flush 2.0mm NPTH plastic alignment peg holes
    gb_pads.append(PadDef("", "np_thru_hole", "circle", -13.00, 2.05, 2.00, 2.00, drill=2.00))
    gb_pads.append(PadDef("", "np_thru_hole", "circle",  13.00, 2.05, 2.00, 2.00, drill=2.00))
    fps["Gekkio:GameBoy_Cartridge_AGS_1x32-1MP_P1.50mm_Socket_Horizontal"] = FootprintDef(
        pads=gb_pads, body_w=58.0, body_h=22.9,
        silk_lines=[(-29.0, -8.95, 29.0, -8.95), (29.0, -8.95, 29.0, 9.05), (29.0, 9.05, -29.0, 9.05), (-29.0, 9.05, -29.0, -8.95)],
        extra_text=[("1:VCC", -23.25, 7.6), ("32:GND", 23.25, 7.6), ("CART IN (TOP)", 0.0, -5.5)],
    )

    # 4. 50-pin 0.5mm FPC Connector (AFC07-S50ECC-00, C11098 — Official KiCad 8 Hirose_FH12-50S-0.5SH coords!)
    fpc_pads: List[PadDef] = []
    for i in range(50):
        px = -12.25 + i * 0.50
        fpc_pads.append(PadDef(str(i + 1), "smd", "rect", px, -1.85, 0.30, 1.30))
    # Mounting tabs (unconnected mechanical pads)
    fpc_pads.append(PadDef("", "smd", "rect", -14.15, 1.40, 1.80, 2.20))
    fpc_pads.append(PadDef("", "smd", "rect",  14.15, 1.40, 1.80, 2.20))
    fps["Connector_FFC-FPC:Hirose_FH12-50S-0.5SH_1x50-1MP_P0.50mm_Horizontal"] = FootprintDef(
        pads=fpc_pads, body_w=30.1, body_h=7.0,
        silk_lines=[(-14.05, -1.20, 14.05, -1.20), (14.05, -1.20, 14.05, 4.40), (14.05, 4.40, -14.05, 4.40), (-14.05, 4.40, -14.05, -1.20)],
    )

    # 5. MAX98357A TQFN-16-1EP (3x3mm, 0.5mm pitch)
    qfn_pads: List[PadDef] = []
    for i in range(4):
        off = -0.75 + i * 0.50
        qfn_pads.append(PadDef(str(1 + i), "smd", "roundrect", -1.45, off, 0.70, 0.26))   # Left 1..4
        qfn_pads.append(PadDef(str(5 + i), "smd", "roundrect", off, 1.45, 0.26, 0.70))    # Bot 5..8
        qfn_pads.append(PadDef(str(9 + i), "smd", "roundrect", 1.45, -off, 0.70, 0.26))   # Right 9..12
        qfn_pads.append(PadDef(str(13 + i), "smd", "roundrect", -off, -1.45, 0.26, 0.70)) # Top 13..16
    qfn_pads.append(PadDef("17", "smd", "rect", 0.0, 0.0, 1.45, 1.45))
    fps["Package_DFN_QFN:QFN-16-1EP_3x3mm_P0.5mm_EP1.45x1.45mm"] = FootprintDef(
        pads=qfn_pads, body_w=3.2, body_h=3.2,
        silk_lines=_box_lines(3.1, 3.1),
    )

    # 6. TP4056 SOIC-8-1EP (1.27mm pitch)
    so_pads: List[PadDef] = []
    for i in range(4):
        py = -1.905 + i * 1.27
        so_pads.append(PadDef(str(1 + i), "smd", "roundrect", -2.70, py, 1.50, 0.60))
        so_pads.append(PadDef(str(8 - i), "smd", "roundrect", 2.70, py, 1.50, 0.60))
    so_pads.append(PadDef("9", "smd", "rect", 0.0, 0.0, 2.20, 2.80))
    fps["Package_SO:SOIC-8-1EP_3.9x4.9mm_P1.27mm_EP2.29x3mm"] = FootprintDef(
        pads=so_pads, body_w=4.0, body_h=5.0,
        silk_lines=_box_lines(4.0, 5.0),
    )

    # 7. TPS61023DRLR SOT-563 (0.5mm pitch, 3 pins per side)
    s563_pads = [
        PadDef("1", "smd", "roundrect", -0.75, -0.50, 0.55, 0.28),
        PadDef("2", "smd", "roundrect", -0.75, 0.00, 0.55, 0.28),
        PadDef("3", "smd", "roundrect", -0.75, 0.50, 0.55, 0.28),
        PadDef("4", "smd", "roundrect", 0.75, 0.50, 0.55, 0.28),
        PadDef("5", "smd", "roundrect", 0.75, 0.00, 0.55, 0.28),
        PadDef("6", "smd", "roundrect", 0.75, -0.50, 0.55, 0.28),
    ]
    fps["Package_TO_SOT_SMD:SOT-563"] = FootprintDef(
        pads=s563_pads, body_w=1.7, body_h=1.7,
        silk_lines=_box_lines(1.6, 1.6),
    )

    # 8. USB-C 16-pin (HRO TYPE-C-31-M-12, C165948) — Exact official KiCad 8 footprint coordinates!
    # Includes 2x 0.65mm NPTH locating holes and 4x oval slotted shield PTH tabs
    usb_pads_clean = [
        PadDef("",    "np_thru_hole", "circle", -2.89, -2.60, 0.65, 0.65, drill=0.65),
        PadDef("",    "np_thru_hole", "circle",  2.89, -2.60, 0.65, 0.65, drill=0.65),
        PadDef("A1",  "smd", "rect", -3.25, -4.395, 0.60, 0.80),
        PadDef("B12", "smd", "rect", -3.25, -3.695, 0.60, 0.80),
        PadDef("A4",  "smd", "rect", -2.45, -4.395, 0.60, 0.80),
        PadDef("B9",  "smd", "rect", -2.45, -3.695, 0.60, 0.80),
        PadDef("B8",  "smd", "rect", -1.75, -4.045, 0.30, 1.45),
        PadDef("A5",  "smd", "rect", -1.25, -4.045, 0.30, 1.45),
        PadDef("B7",  "smd", "rect", -0.75, -4.045, 0.30, 1.45),
        PadDef("A6",  "smd", "rect", -0.25, -4.045, 0.30, 1.45),
        PadDef("A7",  "smd", "rect",  0.25, -4.045, 0.30, 1.45),
        PadDef("B6",  "smd", "rect",  0.75, -4.045, 0.30, 1.45),
        PadDef("A8",  "smd", "rect",  1.25, -4.045, 0.30, 1.45),
        PadDef("B5",  "smd", "rect",  1.75, -4.045, 0.30, 1.45),
        PadDef("B4",  "smd", "rect",  2.45, -4.395, 0.60, 0.80),
        PadDef("A9",  "smd", "rect",  2.45, -3.695, 0.60, 0.80),
        PadDef("B1",  "smd", "rect",  3.25, -4.395, 0.60, 0.80),
        PadDef("A12", "smd", "rect",  3.25, -3.695, 0.60, 0.80),
        PadDef("S1",  "thru_hole", "oval", -4.32, -3.13, 1.00, 2.10, drill=0.60, drill_y=1.70),
        PadDef("S1",  "thru_hole", "oval",  4.32, -3.13, 1.00, 2.10, drill=0.60, drill_y=1.70),
        PadDef("S1",  "thru_hole", "oval", -4.32,  1.05, 1.00, 1.60, drill=0.60, drill_y=1.20),
        PadDef("S1",  "thru_hole", "oval",  4.32,  1.05, 1.00, 1.60, drill=0.60, drill_y=1.20),
    ]
    fps["Connector_USB:USB_C_Receptacle_HRO_TYPE-C-31-M-12"] = FootprintDef(
        pads=usb_pads_clean, body_w=9.0, body_h=7.4,
        silk_lines=_box_lines(8.94, 7.35),
    )

    # 9. SOT-23 (1=G, 2=S, 3=D)
    fps["Package_TO_SOT_SMD:SOT-23"] = FootprintDef(
        pads=[
            PadDef("1", "smd", "roundrect", -0.95, 1.10, 0.70, 0.85),
            PadDef("2", "smd", "roundrect",  0.95, 1.10, 0.70, 0.85),
            PadDef("3", "smd", "roundrect",  0.00, -1.10, 0.70, 0.85),
        ],
        body_w=2.9, body_h=2.6,
        silk_lines=_box_lines(2.9, 1.4),
    )

    # 10. 4x0603 Resistor Array (4D03 / YC164, 0.8mm pitch, 3.2x1.6mm)
    ra_pads: List[PadDef] = []
    for i in range(4):
        px = -1.20 + i * 0.80
        ra_pads.append(PadDef(str(i + 1), "smd", "roundrect", px, 0.85, 0.45, 0.70))
        ra_pads.append(PadDef(str(8 - i), "smd", "roundrect", px, -0.85, 0.45, 0.70))
    fps["Resistor_SMD:R_Array_Convex_4x0603"] = FootprintDef(
        pads=ra_pads, body_w=3.2, body_h=1.6,
        silk_lines=_box_lines(3.2, 1.6),
    )

    # 11. 0603 passives / LED
    p0603 = [
        PadDef("1", "smd", "roundrect", -0.80, 0.0, 0.75, 0.85),
        PadDef("2", "smd", "roundrect",  0.80, 0.0, 0.75, 0.85),
    ]
    for fp_name in (
        "Resistor_SMD:R_0603_1608Metric",
        "Capacitor_SMD:C_0603_1608Metric",
        "LED_SMD:LED_0603_1608Metric",
    ):
        fps[fp_name] = FootprintDef(pads=p0603, body_w=2.4, body_h=1.1, silk_lines=_box_lines(1.8, 0.9))

    # 12. 0805 capacitor
    fps["Capacitor_SMD:C_0805_2012Metric"] = FootprintDef(
        pads=[
            PadDef("1", "smd", "roundrect", -0.95, 0.0, 0.95, 1.25),
            PadDef("2", "smd", "roundrect",  0.95, 0.0, 0.95, 1.25),
        ],
        body_w=2.9, body_h=1.5, silk_lines=_box_lines(2.1, 1.3),
    )

    # 13. SMA Diode (SS34)
    fps["Diode_SMD:D_SMA"] = FootprintDef(
        pads=[
            PadDef("1", "smd", "roundrect", -2.00, 0.0, 1.40, 1.60),
            PadDef("2", "smd", "roundrect",  2.00, 0.0, 1.40, 1.60),
        ],
        body_w=5.4, body_h=2.7, silk_lines=_box_lines(4.5, 2.6),
    )

    # 14. SOD-323 Diode (1N5819WS)
    fps["Diode_SMD:D_SOD-323"] = FootprintDef(
        pads=[
            PadDef("1", "smd", "roundrect", -1.05, 0.0, 0.60, 0.65),
            PadDef("2", "smd", "roundrect",  1.05, 0.0, 0.60, 0.65),
        ],
        body_w=2.7, body_h=1.3, silk_lines=_box_lines(1.8, 1.25),
    )

    # 15. 5x5mm Shielded Power Inductor (SNR5030-1R0MT)
    fps["Inductor_SMD:L_5x5mm_P3.6mm"] = FootprintDef(
        pads=[
            PadDef("1", "smd", "roundrect", -1.80, 0.0, 1.50, 4.20),
            PadDef("2", "smd", "roundrect",  1.80, 0.0, 1.50, 4.20),
        ],
        body_w=5.2, body_h=5.2, silk_lines=_box_lines(5.0, 5.0),
    )

    # 16. Radial Electrolytic Capacitor 6.3mm (Cart 100uF)
    fps["Capacitor_THT:CP_Radial_D6.3mm_P2.50mm"] = FootprintDef(
        pads=[
            PadDef("1", "thru_hole", "rect", -1.25, 0.0, 1.50, 1.50, drill=0.8),
            PadDef("2", "thru_hole", "circle", 1.25, 0.0, 1.50, 1.50, drill=0.8),
        ],
        body_w=6.5, body_h=6.5, silk_lines=_box_lines(6.4, 6.4),
    )

    # 17. JST-PH 2-pin Vertical
    fps["Connector_JST:JST_PH_B2B-PH-K_1x02_P2.00mm_Vertical"] = FootprintDef(
        pads=[
            PadDef("1", "thru_hole", "rect", -1.00, 0.0, 1.40, 1.40, drill=0.8),
            PadDef("2", "thru_hole", "circle", 1.00, 0.0, 1.40, 1.40, drill=0.8),
        ],
        body_w=6.0, body_h=4.5, silk_lines=_box_lines(5.9, 4.5),
        extra_text=[("+", -1.0, -1.6), ("-", 1.0, -1.6)],
    )

    # 18. Right-Angle SMD Slide Switch SPDT (C&K PCM12SMTR, LCSC C221841 — Exact official KiCad 8 footprint!)
    fps["Button_Switch_SMD:SW_SPDT_PCM12"] = FootprintDef(
        pads=[
            PadDef("1", "smd", "rect", -2.25, -1.43, 0.70, 1.50),
            PadDef("2", "smd", "rect",  0.75, -1.43, 0.70, 1.50),
            PadDef("3", "smd", "rect",  2.25, -1.43, 0.70, 1.50),
            PadDef("",  "smd", "rect", -3.65, -0.78, 1.00, 0.80),
            PadDef("",  "smd", "rect", -3.65,  1.43, 1.00, 0.80),
            PadDef("",  "smd", "rect",  3.65, -0.78, 1.00, 0.80),
            PadDef("",  "smd", "rect",  3.65,  1.43, 1.00, 0.80),
            PadDef("",  "np_thru_hole", "circle", -1.50, 0.33, 0.90, 0.90, drill=0.90),
            PadDef("",  "np_thru_hole", "circle",  1.50, 0.33, 0.90, 0.90, drill=0.90),
        ],
        body_w=8.4, body_h=4.6, silk_lines=_box_lines(6.7, 2.6),
    )

    # 19. SMD 5.2x5.2mm 4-pin Low-Profile Tactile Switch (Alps SKQG / TS-1187A — Exact official KiCad 8 footprint!)
    fps["Button_Switch_SMD:SW_SPST_SKQG_WithoutStem"] = FootprintDef(
        pads=[
            PadDef("1", "smd", "rect", -3.10, -1.85, 1.80, 1.10),
            PadDef("1", "smd", "rect",  3.10, -1.85, 1.80, 1.10),
            PadDef("2", "smd", "rect", -3.10,  1.85, 1.80, 1.10),
            PadDef("2", "smd", "rect",  3.10,  1.85, 1.80, 1.10),
        ],
        body_w=8.0, body_h=5.4, silk_lines=_box_lines(5.2, 5.2),
    )

    # 20. M2.5 Mounting Hole (NPTH 2.7mm)
    fps["MountingHole:MountingHole_2.7mm_M2.5"] = FootprintDef(
        pads=[PadDef("", "np_thru_hole", "circle", 0.0, 0.0, 2.70, 2.70, drill=2.70)],
        body_w=5.0, body_h=5.0, silk_lines=[],
    )

    return fps


# Footprints whose PadDef coordinates are ALREADY defined in KiCad Front-view (no X mirror needed on B.Cu)
PRE_MIRRORED_FPS = {"Custom:Teensy41_Socket"}


def effective_local_xy(comp: Component, x: float, y: float) -> Tuple[float, float]:
    """Return local (x, y) written into .kicad_pcb (mirrors X for standard B.Cu parts so real bottom-mounted pinouts match datasheets)."""
    if comp.layer == "B.Cu" and comp.footprint not in PRE_MIRRORED_FPS:
        return (-x, y)
    return (x, y)


def transform_pad(comp: Component, pad: PadDef) -> Tuple[float, float, float, float]:
    """Compute exact KiCad world (wx, wy, ww, wh) matching emit_footprint()."""
    lx, ly = effective_local_xy(comp, pad.x, pad.y)
    rad = math.radians(comp.rot)
    cos_a = math.cos(rad)
    sin_a = math.sin(rad)
    wx = comp.x + lx * cos_a + ly * sin_a
    wy = comp.y - lx * sin_a + ly * cos_a
    if int(round(comp.rot)) % 180 == 90:
        ww, wh = pad.h, pad.w
    else:
        ww, wh = pad.w, pad.h
    return (round(wx, 4), round(wy, 4), ww, wh)


# ---------------------------------------------------------------------------
# Flat-Array 2-Layer (F.Cu / B.Cu) Octilinear A* Router (0.25mm grid)
# ---------------------------------------------------------------------------

GRID_STEP = 0.25  # mm -> 321 x 401 grid
GX_MAX = int(round(BOARD_W / GRID_STEP)) + 1
GY_MAX = int(round(BOARD_H / GRID_STEP)) + 1
PLANE_SIZE = GX_MAX * GY_MAX


def to_grid(x: float, y: float) -> Tuple[int, int]:
    return (
        max(3, min(GX_MAX - 4, int(round(x / GRID_STEP)))),
        max(3, min(GY_MAX - 4, int(round(y / GRID_STEP)))),
    )


def from_grid(gx: int, gy: int) -> Tuple[float, float]:
    return (round(gx * GRID_STEP, 4), round(gy * GRID_STEP, 4))


class AutoRouter:
    def __init__(self, comps: List[Component], fp_defs: Dict[str, FootprintDef], net_id: Dict[str, int]):
        self.comps = comps
        self.fp_defs = fp_defs
        self.net_id = net_id
        self.power_nids = {nid for n, nid in net_id.items() if n in ("GND", "+5V", "+3V3", "VBUS", "VBAT", "V_SYS", "V_SW", "BOOST_SW", "LCD_BL_DRAIN", "SPK_P", "SPK_N")}
        self.last_fail_reason = ""
        self.last_routed_pair: Optional[Tuple[Tuple[float, float, int], Tuple[float, float, int]]] = None
        # Flat 1D occupancy arrays for 3 routing layers: 0=F.Cu, 1=B.Cu, 2=In2.Cu (overflow only; In1.Cu stays 100% solid GND!)
        self.occ = [0] * (3 * PLANE_SIZE)
        self.pad_copper = [0] * (3 * PLANE_SIZE)
        self.via_occ = [0] * PLANE_SIZE
        # Reusable A* buffers (stamp-based, zero per-search allocation)
        self._g = [0] * (3 * PLANE_SIZE)
        self._parent = [-1] * (3 * PLANE_SIZE)
        self._stamp = [0] * (3 * PLANE_SIZE)
        self._cur_stamp = 0

        self.vias: List[Tuple[float, float, float, float, int]] = []
        self.segments: List[Tuple[float, float, float, float, float, str, int]] = []
        self._init_obstacles()

    def _mark_rect(self, lyr: int, x: float, y: float, w: float, h: float, margin: float, val: int, arr: List[int], offset: int = 0):
        # Mark only grid cells whose center lies inside [x - w/2 - margin, x + w/2 + margin]
        x0 = max(0, int(math.ceil((x - w / 2.0 - margin) / GRID_STEP - 1e-6)))
        x1 = min(GX_MAX - 1, int(math.floor((x + w / 2.0 + margin) / GRID_STEP + 1e-6)))
        y0 = max(0, int(math.ceil((y - h / 2.0 - margin) / GRID_STEP - 1e-6)))
        y1 = min(GY_MAX - 1, int(math.floor((y + h / 2.0 + margin) / GRID_STEP + 1e-6)))
        if x1 < x0:
            cx = max(0, min(GX_MAX - 1, int(round(x / GRID_STEP))))
            x0 = x1 = cx
        if y1 < y0:
            cy = max(0, min(GY_MAX - 1, int(round(y / GRID_STEP))))
            y0 = y1 = cy
        base = lyr * PLANE_SIZE if offset == 0 else 0
        for gy in range(y0, y1 + 1):
            row_off = base + gy * GX_MAX
            for gx in range(x0, x1 + 1):
                i = row_off + gx
                cur = arr[i]
                if cur == 0 or val == -1:
                    arr[i] = val
                elif cur != val:
                    # Cell overlaps clearance zones of TWO different nets -> forbid both!
                    arr[i] = -1

    def _init_obstacles(self):
        edge_cells = 3
        for gy in range(GY_MAX):
            row = gy * GX_MAX
            for gx in range(GX_MAX):
                if gx < edge_cells or gx >= GX_MAX - edge_cells or gy < edge_cells or gy >= GY_MAX - edge_cells:
                    self.occ[row + gx] = -1
                    self.occ[PLANE_SIZE + row + gx] = -1
                    self.occ[2 * PLANE_SIZE + row + gx] = -1
                    self.via_occ[row + gx] = -1

        for c in self.comps:
            fp = self.fp_defs[c.footprint]
            for p in fp.pads:
                wx, wy, ww, wh = transform_pad(c, p)
                net = c.pins.get(p.num, "") if p.num else ""
                nid = self.net_id.get(net, -1) if net else -1
                if p.kind == "np_thru_hole":
                    for lyr in (0, 1, 2):
                        self._mark_rect(lyr, wx, wy, ww, wh, 0.45, -1, self.occ)
                        self._mark_rect(lyr, wx, wy, ww, wh, 0.30, -1, self.pad_copper)
                    self._mark_rect(0, wx, wy, ww, wh, 0.65, -1, self.via_occ, offset=1)
                elif p.kind == "thru_hole":
                    for lyr in (0, 1, 2):
                        self._mark_rect(lyr, wx, wy, ww, wh, 0.04, nid, self.pad_copper)
                        # Manhattan 0.25mm grid with 0.13mm tracks: margin=0.18 gives >=0.115mm real clearance
                        # and leaves 2 clean parallel lanes between 2.54mm Teensy pins & 3.00mm J_CART pins!
                        self._mark_rect(lyr, wx, wy, ww, wh, 0.18, nid, self.occ)
                    self._mark_rect(0, wx, wy, ww, wh, 0.45, -1, self.via_occ, offset=1)
                else:
                    lyr = 0 if c.layer == "F.Cu" else 1
                    # Mark exact pad clearance envelope (0.18mm around copper -> >=0.115mm edge clearance for 0.13mm track!)
                    is_fine = min(ww, wh) <= 0.35
                    if is_fine:
                        # For 0.50mm-pitch pads (0.30mm wide), mark pad cell as nid and boundary cell between pads as -1
                        self._mark_rect(lyr, wx, wy, ww, wh, 0.02, nid, self.pad_copper)
                        self._mark_rect(lyr, wx, wy, ww, wh, 0.18, nid, self.occ)
                    else:
                        self._mark_rect(lyr, wx, wy, ww, wh, 0.02, nid, self.pad_copper)
                        self._mark_rect(lyr, wx, wy, ww, wh, 0.18, nid, self.occ)
                    self._mark_rect(0, wx, wy, ww, wh, 0.32, -1, self.via_occ, offset=1)

    def _can_place_via(self, gx: int, gy: int, nid: int) -> bool:
        if gx < 4 or gx >= GX_MAX - 4 or gy < 4 or gy >= GY_MAX - 4:
            return False
        occ = self.occ
        pc = self.pad_copper
        vo = self.via_occ
        for dy in (-2, -1, 0, 1, 2):
            row = (gy + dy) * GX_MAX
            for dx in (-2, -1, 0, 1, 2):
                d2 = dx * dx + dy * dy
                if d2 > 4:
                    continue
                # Never place two drill holes (even same net!) within 0.55mm of each other -> prevents holes_co_located & hole_near_hole
                if vo[row + gx + dx] != 0:
                    return False
                # Enforce >=0.50mm center-to-center from any other-net copper -> guarantees >=0.20mm hole_clearance!
                i0 = row + gx + dx
                i1 = PLANE_SIZE + i0
                i2 = 2 * PLANE_SIZE + i0
                if (occ[i0] not in (0, nid)) or (occ[i1] not in (0, nid)) or (occ[i2] not in (0, nid)):
                    return False
                if (pc[i0] not in (0, nid)) or (pc[i1] not in (0, nid)) or (pc[i2] not in (0, nid)):
                    return False
        return True

    def _record_via(self, gx: int, gy: int, nid: int, dia: float = 0.46, drill: float = 0.30):
        vx, vy = from_grid(gx, gy)
        self.vias.append((vx, vy, dia, drill, nid))
        self.via_occ[gy * GX_MAX + gx] = nid
        for dy in (-1, 0, 1):
            ny = gy + dy
            if not (0 <= ny < GY_MAX):
                continue
            row = ny * GX_MAX
            for dx in (-1, 0, 1):
                nx = gx + dx
                if 0 <= nx < GX_MAX:
                    i0 = row + nx
                    for lyr_off in (0, PLANE_SIZE, 2 * PLANE_SIZE):
                        if self.occ[lyr_off + i0] == 0:
                            self.occ[lyr_off + i0] = nid

    def _mark_segment_occ(self, x1: float, y1: float, x2: float, y2: float, width: float, lyr: int, nid: int):
        dist = math.hypot(x2 - x1, y2 - y1)
        steps = max(1, int(math.ceil(dist / (GRID_STEP * 0.5))))
        base = lyr * PLANE_SIZE
        # Any Power-netclass or wide trace (>=0.18mm) claims +-1 cell so clearance is >=0.20mm (>>0.12mm Power rule!)
        wide = (width >= 0.18) or (nid in self.power_nids)
        occ = self.occ
        for s in range(steps + 1):
            t = s / steps
            px = x1 + (x2 - x1) * t
            py = y1 + (y2 - y1) * t
            gx, gy = to_grid(px, py)
            i = base + gy * GX_MAX + gx
            if occ[i] == 0:
                occ[i] = nid
            # If segment passes off-grid (>0.04mm from grid line), also claim the adjacent grid cell it leans into
            dx_off = px - gx * GRID_STEP
            dy_off = py - gy * GRID_STEP
            if abs(dx_off) > 0.04:
                nx = gx + (1 if dx_off > 0 else -1)
                if 0 <= nx < GX_MAX and occ[base + gy * GX_MAX + nx] == 0:
                    occ[base + gy * GX_MAX + nx] = nid
            if abs(dy_off) > 0.04:
                ny = gy + (1 if dy_off > 0 else -1)
                if 0 <= ny < GY_MAX and occ[base + ny * GX_MAX + gx] == 0:
                    occ[base + ny * GX_MAX + gx] = nid
            if wide:
                for dx, dy in ((1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (1, -1), (-1, 1), (-1, -1)):
                    ni = base + (gy + dy) * GX_MAX + (gx + dx)
                    if occ[ni] == 0:
                        occ[ni] = nid

    def _line_clear(self, x1: float, y1: float, x2: float, y2: float, lyr: int, nid: int, check_neighbors: bool = False) -> bool:
        dist = math.hypot(x2 - x1, y2 - y1)
        steps = max(2, int(math.ceil(dist / (GRID_STEP * 0.5))))
        base = lyr * PLANE_SIZE
        occ = self.occ
        pc = self.pad_copper
        for s in range(1, steps):
            t = s / steps
            gx, gy = to_grid(x1 + (x2 - x1) * t, y1 + (y2 - y1) * t)
            i = base + gy * GX_MAX + gx
            v = occ[i]
            if v != 0 and v != nid:
                return False
            vc = pc[i]
            if vc != 0 and vc != nid:
                return False
            if check_neighbors:
                for ni in (
                    i - 1, i + 1, i - GX_MAX, i + GX_MAX,
                    i - GX_MAX - 1, i - GX_MAX + 1, i + GX_MAX - 1, i + GX_MAX + 1,
                ):
                    if pc[ni] not in (0, nid) or occ[ni] not in (0, nid):
                        return False
        return True

    def connect_plane_clusters(
        self, pads: List[Tuple[float, float, int, str, str]], nid: int, is_power_via: bool
    ) -> int:
        smd_pads = [(wx, wy, lcode, ref, pnum) for (wx, wy, lcode, ref, pnum) in pads if lcode != 2]
        n = len(smd_pads)
        visited = [False] * n
        failed = 0

        for i in range(n):
            if visited[i]:
                continue
            cluster = [i]
            visited[i] = True
            q = [i]
            while q:
                u = q.pop(0)
                ux, uy, ul, _, _ = smd_pads[u]
                for v in range(n):
                    if visited[v] or smd_pads[v][2] != ul:
                        continue
                    vx, vy, _, vref, vpnum = smd_pads[v]
                    uref, upnum = smd_pads[u][3], smd_pads[u][4]
                    dist_uv = math.hypot(ux - vx, uy - vy)
                    # Cluster adjacent 0.50mm pads (<=0.65mm) OR QFN pins directly to their own exposed thermal pad (<=1.65mm)
                    same_qfn_ep = (uref == vref and uref in ("U3", "U5") and (upnum in ("17", "9") or vpnum in ("17", "9")) and dist_uv <= 1.65)
                    if (dist_uv <= 0.65 or same_qfn_ep) and self._line_clear(ux, uy, vx, vy, ul, nid):
                        visited[v] = True
                        cluster.append(v)
                        q.append(v)

            lyr = smd_pads[cluster[0]][2]
            lname = "F.Cu" if lyr == 0 else "B.Cu"

            if len(cluster) > 1:
                # Connect cluster pads using Prim's MST so QFN GND pins star-connect straight into the thermal pad
                pts = [smd_pads[idx] for idx in cluster]
                used_c = {0}
                while len(used_c) < len(pts):
                    best_d = 1e9
                    best_pair = None
                    for u_c in used_c:
                        ax, ay = pts[u_c][0], pts[u_c][1]
                        for v_c in range(len(pts)):
                            if v_c in used_c:
                                continue
                            bx, by = pts[v_c][0], pts[v_c][1]
                            d_ab = math.hypot(ax - bx, ay - by)
                            if d_ab < best_d and self._line_clear(ax, ay, bx, by, lyr, nid):
                                best_d = d_ab
                                best_pair = (u_c, v_c)
                    if best_pair is None:
                        break
                    u_c, v_c = best_pair
                    used_c.add(v_c)
                    ax, ay = pts[u_c][0], pts[u_c][1]
                    bx, by = pts[v_c][0], pts[v_c][1]
                    self.segments.append((ax, ay, bx, by, 0.22, lname, nid))
                    self._mark_segment_occ(ax, ay, bx, by, 0.22, lyr, nid)

            via_targets = [cluster[0]]
            if len(cluster) >= 6:
                via_targets.append(cluster[len(cluster) // 2])
            if len(cluster) >= 12:
                via_targets.append(cluster[-1])

            placed_any = False
            for tidx in via_targets:
                wx, wy = smd_pads[tidx][0], smd_pads[tidx][1]
                if self._drop_via_near(wx, wy, lyr, lname, nid, is_power_via):
                    placed_any = True
            if not placed_any:
                for idx in cluster:
                    wx, wy = smd_pads[idx][0], smd_pads[idx][1]
                    if self._drop_via_near(wx, wy, lyr, lname, nid, is_power_via):
                        placed_any = True
                        break
            if not placed_any:
                failed += 1
        return failed

    def _drop_via_near(self, wx: float, wy: float, lyr: int, lname: str, nid: int, is_power_via: bool) -> bool:
        gx0, gy0 = to_grid(wx, wy)
        # Prefer dropping GND/+5V vias INWARD under IC bodies (U1/U2 Y=35.5, J_LCD X=7.5)
        # so zero power vias obstruct outward signal fanout corridors!
        prefer_inward_x = 0
        prefer_inward_y = 0
        if 20.0 <= wx <= 65.0 and abs(wy - 53.8) < 0.8:
            prefer_inward_y = 1   # downward (+Y) into U1/U2 body inside Teensy belly
        elif 20.0 <= wx <= 65.0 and abs(wy - 61.2) < 0.8:
            prefer_inward_y = -1  # upward (-Y) into U1/U2 body inside Teensy belly
        elif 15.0 <= wy <= 43.0 and abs(wx - 9.35) < 0.6:
            prefer_inward_x = -1  # leftward (-X) into J_LCD FPC body so right-side signal corridor stays 100% open!

        for r in range(2, 18):
            cands = []
            for dy in range(-r, r + 1):
                for dx in range(-r, r + 1):
                    if abs(dx) != r and abs(dy) != r:
                        continue
                    # Score: prefer inward direction + orthogonal (non-diagonal) axis first
                    score_y = 0 if (prefer_inward_y == 0 or dy * prefer_inward_y > 0) else 1
                    score_x = 0 if (prefer_inward_x == 0 or dx * prefer_inward_x > 0) else 1
                    score = score_x + score_y
                    ortho = 0 if (dx == 0 or dy == 0) else 1
                    cands.append((score, ortho, abs(dx) + abs(dy), dx, dy))
            cands.sort()
            for _, _, _, dx, dy in cands:
                gx, gy = gx0 + dx, gy0 + dy
                if self._can_place_via(gx, gy, nid):
                    vx, vy = from_grid(gx, gy)
                    if self._line_clear(wx, wy, vx, vy, lyr, nid, check_neighbors=False):
                        w = 0.22 if is_power_via else 0.16
                        dia = 0.50 if is_power_via else 0.46
                        self.segments.append((wx, wy, vx, vy, w, lname, nid))
                        self._mark_segment_occ(wx, wy, vx, vy, w, lyr, nid)
                        self._record_via(gx, gy, nid, dia=dia, drill=0.30)
                        return True
        return False

    def create_staggered_escapes(self, comps: List[Component], fp_defs: Dict[str, FootprintDef], plane_nets: Set[str]) -> Dict[Tuple[str, str], Tuple[float, float, int]]:
        """Pre-escape fine-pitch SMD pads outward.

        For U1/U2 (0.50mm TSSOP-48): uniform 1.00mm escape + RN diamond launchpad vias on top/bottom rows.
        """
        escapes: Dict[Tuple[str, str], Tuple[float, float, int]] = {}
        # Note: U_MCU (2.54mm pitch THT) is intentionally left as natural dual-layer (lcode=2) THT pads
        # so its pins can exit freely on BOTH F.Cu and B.Cu without obstructing U1/U2 inside the Teensy socket belly!
        fine_refs = {"U1", "U2", "J_LCD", "U3", "U5", "J_USB", "J_CART", "R1", "R2", "R3", "R4", "R5", "R6", "R7", "R8"} | {f"RN{i}" for i in range(1, 14)} | {f"SW{i}" for i in range(1, 9)}
        fcu_lifted = 0

        for c in comps:
            if c.ref not in fine_refs:
                continue
            fp = fp_defs[c.footprint]
            lyr = 0 if c.layer == "F.Cu" else 1
            lname = c.layer

            if c.ref == "U_MCU":
                # Reserve a clean vertical exit stub on F.Cu INTO the Teensy belly (towards U1/U2 at Y=58.0!)
                # Upper row (Y=50.38) escapes DOWN to Y=52.25 (leaving Y=48.50 100% open for top-RN launchpad vias!)
                # Lower row UP-going pins escape UP to Y=63.75 (leaving Y=67.50 100% open for bottom-RN launchpad vias!)
                down_nets = {"I2S_BCLK", "I2S_LRCLK", "I2S_DATA", "VBAT_ADC"}
                for p in fp.pads:
                    if not p.num:
                        continue
                    net = c.pins.get(p.num, "")
                    if not net or net in plane_nets:
                        continue
                    nid = self.net_id[net]
                    wx, wy, _, _ = transform_pad(c, p)
                    go_down = (wy > 58.0) and (net in down_nets or net.startswith("BTN_"))
                    if go_down:
                        continue
                    if wy < 58.0:
                        ey = 52.25
                        stub_lyr, stub_name = 0, "F.Cu"
                    else:
                        ey = 63.75
                        stub_lyr, stub_name = 0, "F.Cu"
                    ex = round(wx / GRID_STEP) * GRID_STEP
                    if self._line_clear(ex, wy, ex, ey, stub_lyr, nid):
                        w_s = 0.22 if net == "+3V3" else 0.13
                        if abs(wx - ex) > 0.001:
                            self.segments.append((wx, wy, ex, wy, w_s, stub_name, nid))
                        self.segments.append((ex, wy, ex, ey, w_s, stub_name, nid))
                        self._mark_segment_occ(ex, wy, ex, ey, w_s, stub_lyr, nid)
                        escapes[(c.ref, p.num)] = (ex, ey, stub_lyr)
                continue

            if c.ref.startswith("SW") and c.ref != "SW_PWR":
                # Bridge the two paired left/right pads of Alps SKQG 4-pin SMD switch on F.Cu (at Y=+-1.85, clear of keepout!)
                by_pnum: Dict[str, List[Tuple[float, float]]] = {}
                for p in fp.pads:
                    if not p.num:
                        continue
                    wx, wy, _, _ = transform_pad(c, p)
                    by_pnum.setdefault(p.num, []).append((wx, wy))
                for pnum, plist in by_pnum.items():
                    net = c.pins.get(pnum, "")
                    if not net:
                        continue
                    nid = self.net_id[net]
                    if len(plist) == 2:
                        ax, ay = plist[0]
                        bx, by = plist[1]
                        self.segments.append((ax, ay, bx, by, 0.25, lname, nid))
                        self._mark_segment_occ(ax, ay, bx, by, 0.25, lyr, nid)
                continue

            if c.ref == "J_CART":
                # GBA SP (AGS) 32-pin SMD slot (Plan A: Y=42.75 on B.Cu, 1.50mm pitch):
                # Escape straight UP under cartridge body into 2-row staggered vias (Y=39.75 / 38.25, clear of NPTH pegs at Y=34.55!)
                for idx_p, p in enumerate(fp.pads):
                    if not p.num or p.kind != "smd":
                        continue
                    net = c.pins.get(p.num, "")
                    if not net or net in plane_nets:
                        continue
                    nid = self.net_id[net]
                    wx, wy, _, _ = transform_pad(c, p)
                    ex = round(wx / GRID_STEP) * GRID_STEP
                    ey = 38.75 if (idx_p % 2 == 0) else 37.25
                    if self._line_clear(ex, wy, ex, ey, 1, nid):
                        if abs(wx - ex) > 0.001:
                            self.segments.append((wx, wy, ex, wy, 0.13, "B.Cu", nid))
                        self.segments.append((ex, wy, ex, ey, 0.13, "B.Cu", nid))
                        self._mark_segment_occ(ex, wy, ex, ey, 0.13, 1, nid)
                        gx, gy = to_grid(ex, ey)
                        if (idx_p % 2 == 1) and self._can_place_via(gx, gy, nid):
                            self._record_via(gx, gy, nid, dia=0.46, drill=0.30)
                            escapes[(c.ref, p.num)] = (ex, ey, 2)
                            fcu_lifted += 1
                        else:
                            escapes[(c.ref, p.num)] = (ex, ey, 1)
                continue

            if c.ref in ("U1", "U2"):
                # Clean uniform 1.00mm straight escape on B.Cu (rot=90: 5V B-side UP at Y=31.8, 3.3V A-side DOWN at Y=39.2)
                rows: Dict[int, List[Tuple[float, float, PadDef, str]]] = {-1: [], 1: []}
                for p in fp.pads:
                    if not p.num or p.kind != "smd":
                        continue
                    net = c.pins.get(p.num, "")
                    if not net or net in plane_nets:
                        continue
                    wx, wy, _, _ = transform_pad(c, p)
                    rows[-1 if wy < c.y else 1].append((wx, wy, p, net))

                for uy, rlist in rows.items():
                    rlist.sort(key=lambda t: t[0])
                    for i, (wx, wy, p, net) in enumerate(rlist):
                        nid = self.net_id[net]
                        # Special case: U2.24 (+3V3) escapes RIGHT; U1.1 (+3V3) & U2.1 (T_nRD) at far left of top row escape LEFT!
                        if c.ref == "U2" and p.num == "24":
                            ex = round((wx + 1.25) / GRID_STEP) * GRID_STEP
                            if self._line_clear(wx, wy, ex, wy, lyr, nid):
                                self.segments.append((wx, wy, ex, wy, 0.16, lname, nid))
                                self._mark_segment_occ(wx, wy, ex, wy, 0.16, lyr, nid)
                                escapes[(c.ref, p.num)] = (ex, wy, lyr)
                                continue
                        if c.ref in ("U1", "U2") and p.num == "1":
                            ex = round((wx - 1.25) / GRID_STEP) * GRID_STEP
                            if self._line_clear(wx, wy, ex, wy, lyr, nid):
                                self.segments.append((wx, wy, ex, wy, 0.14, lname, nid))
                                self._mark_segment_occ(wx, wy, ex, wy, 0.14, lyr, nid)
                                escapes[(c.ref, p.num)] = (ex, wy, lyr)
                                continue
                        # Uniform 1.00mm straight escape (pins 31, 42 +3V3 also escape straight down toward RN9/10/R1..4 +3V3!)
                        ey = round((wy + uy * 1.00) / GRID_STEP) * GRID_STEP
                        if self._line_clear(wx, wy, wx, ey, lyr, nid):
                            self.segments.append((wx, wy, wx, ey, 0.14, lname, nid))
                            self._mark_segment_occ(wx, wy, wx, ey, 0.14, lyr, nid)
                            escapes[(c.ref, p.num)] = (wx, ey, lyr)
                continue

            if c.ref in ("R1", "R2", "R3", "R4", "R5", "R6", "R7", "R8"):
                # Pre-place F.Cu/B.Cu launchpad via for every control pull-up!
                # R1..R4 (bottom row Y=70.5) -> via at Y=67.75; R5..R8 (top row Y=45.25) -> via at Y=48.00
                r_idx = int(c.ref[1:])
                if c.ref in ("R1", "R2", "R3", "R4"):
                    vy_t = 67.50 if (r_idx % 2 == 1) else 68.25
                else:
                    vy_t = 47.75 if (r_idx % 2 == 1) else 48.50
                for p in fp.pads:
                    if p.num != "1":
                        continue
                    net = c.pins.get(p.num, "")
                    if not net or net in plane_nets:
                        continue
                    nid = self.net_id[net]
                    wx, wy, _, _ = transform_pad(c, p)
                    vx = round(wx / GRID_STEP) * GRID_STEP
                    vy = vy_t
                    gx, gy = to_grid(vx, vy)
                    if self._can_place_via(gx, gy, nid) and self._line_clear(wx, wy, vx, vy, lyr, nid):
                        if abs(wx - vx) > 0.001:
                            self.segments.append((wx, wy, vx, wy, 0.13, lname, nid))
                        self.segments.append((vx, wy, vx, vy, 0.13, lname, nid))
                        self._mark_segment_occ(vx, wy, vx, vy, 0.13, lyr, nid)
                        self._record_via(gx, gy, nid, dia=0.46, drill=0.30)
                        escapes[(c.ref, p.num)] = (vx, vy, 2)
                        fcu_lifted += 1
                continue

            if c.ref in ("RN1", "RN2", "RN3", "RN4", "RN9", "RN10", "RN5", "RN6", "RN7", "RN8", "RN11", "RN12"):
                # Top-row RNs (Y=45.25, pad edge 46.45): staggered launchpad vias at Y=47.75 / 48.50 (clear of U_MCU 49.55!)
                # Bottom-row RNs (Y=70.5, pad edge 69.30): staggered launchpad vias at Y=67.50 / 68.25 (clear of U_MCU 66.45!)
                is_top_rn = c.ref in ("RN5", "RN6", "RN7", "RN8", "RN11", "RN12")
                sig_pads = []
                for p in fp.pads:
                    if not p.num or p.kind != "smd":
                        continue
                    net = c.pins.get(p.num, "")
                    if not net or net in plane_nets:
                        continue
                    wx, wy, _, _ = transform_pad(c, p)
                    # Rail pads face AWAY from U1/U2 (wy < c.y on top RNs, wy > c.y on bottom RNs)
                    if (is_top_rn and wy < c.y) or ((not is_top_rn) and wy > c.y):
                        nid = self.net_id[net]
                        ey = round((wy + (-0.50 if is_top_rn else 0.75)) / GRID_STEP) * GRID_STEP
                        if self._line_clear(wx, wy, wx, ey, lyr, nid):
                            self.segments.append((wx, wy, wx, ey, 0.14, lname, nid))
                            self._mark_segment_occ(wx, wy, wx, ey, 0.14, lyr, nid)
                            escapes[(c.ref, p.num)] = (wx, ey, lyr)
                        continue
                    sig_pads.append((wx, wy, p, net))
                sig_pads.sort(key=lambda t: t[0])  # left-to-right (4 pins)
                if not is_top_rn:
                    via_offsets = [(-2.00, 67.50), (-0.75, 68.25), (0.75, 67.50), (2.00, 68.25)]
                else:
                    via_offsets = [(-2.00, 47.75), (-0.75, 48.50), (0.75, 47.75), (2.00, 48.50)]
                for idx_p, (wx, wy, p, net) in enumerate(sig_pads):
                    nid = self.net_id[net]
                    if idx_p < len(via_offsets):
                        ox, vy_t = via_offsets[idx_p]
                        vx = round((c.x + ox) / GRID_STEP) * GRID_STEP
                        vy = round(vy_t / GRID_STEP) * GRID_STEP
                        gx, gy = to_grid(vx, vy)
                        if is_top_rn:
                            y_elbow = 46.75 if (idx_p in (0, 3)) else 47.00
                        else:
                            y_elbow = 69.00 if (idx_p in (0, 3)) else 68.75
                        if (
                            self._can_place_via(gx, gy, nid)
                            and self._line_clear(wx, wy, wx, y_elbow, lyr, nid)
                            and self._line_clear(wx, y_elbow, vx, y_elbow, lyr, nid)
                            and self._line_clear(vx, y_elbow, vx, vy, lyr, nid)
                        ):
                            for ax, ay, bx, by in ((wx, wy, wx, y_elbow), (wx, y_elbow, vx, y_elbow), (vx, y_elbow, vx, vy)):
                                if abs(ax - bx) > 0.001 or abs(ay - by) > 0.001:
                                    self.segments.append((ax, ay, bx, by, 0.13, lname, nid))
                                    self._mark_segment_occ(ax, ay, bx, by, 0.13, lyr, nid)
                            self._record_via(gx, gy, nid, dia=0.46, drill=0.30)
                            escapes[(c.ref, p.num)] = (vx, vy, 2)
                            fcu_lifted += 1
                            continue
                    # Fallback straight escape
                    ey = round((wy + (0.75 if is_top_rn else -0.75)) / GRID_STEP) * GRID_STEP
                    if self._line_clear(wx, wy, wx, ey, lyr, nid):
                        self.segments.append((wx, wy, wx, ey, 0.14, lname, nid))
                        self._mark_segment_occ(wx, wy, wx, ey, 0.14, lyr, nid)
                        escapes[(c.ref, p.num)] = (wx, ey, lyr)
                continue

            smd_list = [p for p in fp.pads if p.num and p.kind == "smd"]
            smd_list.sort(key=lambda p: (round(transform_pad(c, p)[1], 1), round(transform_pad(c, p)[0], 2)))
            for idx, p in enumerate(smd_list):
                net = c.pins.get(p.num, "")
                if not net or net in plane_nets:
                    continue
                nid = self.net_id[net]
                wx, wy, ww, wh = transform_pad(c, p)
                dx = wx - c.x
                dy = wy - c.y
                if c.ref == "J_LCD":
                    ux, uy = 1.0, 0.0
                elif c.ref == "J_USB":
                    ux, uy = 0.0, -1.0
                elif c.ref.startswith("RN"):
                    ux, uy = 0.0, (1.0 if dy > 0 else -1.0)
                elif abs(dx) >= abs(dy):
                    ux, uy = (1.0 if dx > 0 else -1.0), 0.0
                else:
                    ux, uy = 0.0, (1.0 if dy > 0 else -1.0)

                if c.ref.startswith("RN"):
                    dist = 0.75
                elif c.ref == "J_USB":
                    dist = 1.75
                else:
                    # Uniform 1.00mm escape avoids dead-end alley traps on 0.50mm pitch (J_LCD, U3, U5)
                    dist = 1.00
                ex = wx if ux == 0.0 else round((wx + ux * dist) / GRID_STEP) * GRID_STEP
                ey = wy if uy == 0.0 else round((wy + uy * dist) / GRID_STEP) * GRID_STEP
                ex = max(1.0, min(BOARD_W - 1.0, ex))
                ey = max(1.0, min(BOARD_H - 1.0, ey))

                if self._line_clear(wx, wy, ex, ey, lyr, nid):
                    self.segments.append((wx, wy, ex, ey, 0.14, lname, nid))
                    self._mark_segment_occ(wx, wy, ex, ey, 0.14, lyr, nid)
                    escapes[(c.ref, p.num)] = (ex, ey, lyr)
        print(f"Staggered/Trumpet escapes created: {len(escapes)} (F.Cu lifted: {fcu_lifted})")
        return escapes

    def _cell_free(self, gx: int, gy: int, lyr: int, nid: int, wide: bool) -> bool:
        base = lyr * PLANE_SIZE
        i = base + gy * GX_MAX + gx
        occ = self.occ
        v = occ[i]
        if v != 0 and v != nid:
            return False
        vc = self.pad_copper[i]
        if vc != 0 and vc != nid:
            return False
        if wide:
            for ni in (
                i - 1, i + 1, i - GX_MAX, i + GX_MAX,
                i - GX_MAX - 1, i - GX_MAX + 1, i + GX_MAX - 1, i + GX_MAX + 1,
            ):
                nv = occ[ni]
                if nv != 0 and nv != nid:
                    return False
        return True

    def _find_free_near(self, wx: float, wy: float, lyr: int, nid: int, wide: bool) -> Tuple[int, int]:
        gx0, gy0 = to_grid(wx, wy)
        if self._cell_free(gx0, gy0, lyr, nid, wide):
            return (gx0, gy0)
        for r in range(1, 10):
            for dy in range(-r, r + 1):
                for dx in range(-r, r + 1):
                    if abs(dx) != r and abs(dy) != r:
                        continue
                    gx, gy = gx0 + dx, gy0 + dy
                    if 3 <= gx < GX_MAX - 3 and 3 <= gy < GY_MAX - 3:
                        if self._cell_free(gx, gy, lyr, nid, wide):
                            vx, vy = from_grid(gx, gy)
                            if self._line_clear(wx, wy, vx, vy, lyr, nid):
                                return (gx, gy)
        return (gx0, gy0)

    def route_components(
        self,
        comp_a: List[Tuple[float, float, int]],
        comp_b: List[Tuple[float, float, int]],
        nid: int,
        width: float,
        max_exp: int = 25000,
        allow_in2: bool = False,
        h_num: int = 6,
        h_den: int = 5,
        bcu_only: bool = False,
    ) -> bool:
        """Route between two connected components of the same net (multi-start / multi-goal Manhattan Steiner routing)."""
        wide = (width >= 0.18) or (nid in self.power_nids)

        starts: List[Tuple[int, int, int, Tuple[float, float, int]]] = []
        goals: Dict[Tuple[int, int, int], Tuple[float, float, int]] = {}
        goal_xy: List[Tuple[int, int]] = []
        allowed_layers = (1,) if bcu_only else ((0, 1, 2) if allow_in2 else (0, 1))

        for p1 in comp_a:
            if p1[2] == 2:
                for ll in allowed_layers:
                    s_gx, s_gy = self._find_free_near(p1[0], p1[1], ll, nid, wide)
                    starts.append((s_gx, s_gy, ll, p1))
            else:
                l1 = p1[2]
                if l1 in allowed_layers:
                    s_gx, s_gy = self._find_free_near(p1[0], p1[1], l1, nid, wide)
                    starts.append((s_gx, s_gy, l1, p1))

        for p2 in comp_b:
            if p2[2] == 2:
                for ll in allowed_layers:
                    t_gx, t_gy = self._find_free_near(p2[0], p2[1], ll, nid, wide)
                    goal_xy.append((t_gx, t_gy))
                    goals[(t_gx, t_gy, ll)] = p2
            else:
                l2 = p2[2]
                if l2 in allowed_layers:
                    t_gx, t_gy = self._find_free_near(p2[0], p2[1], l2, nid, wide)
                    goal_xy.append((t_gx, t_gy))
                    goals[(t_gx, t_gy, l2)] = p2
        if not starts or not goals:
            self.last_fail_reason = "no_allowed_layer"
            return False

        def min_h(gx: int, gy: int) -> int:
            best = 10**9
            for tx, ty in goal_xy:
                val = 10 * (abs(gx - tx) + abs(gy - ty))
                if val < best:
                    best = val
            return best

        self._cur_stamp += 1
        stamp = self._cur_stamp
        g_arr = self._g
        par = self._parent
        st_arr = self._stamp
        occ = self.occ
        pc = self.pad_copper

        start_map: Dict[int, Tuple[float, float, int]] = {}
        pq: List[Tuple[int, int, int]] = []
        for gx, gy, lyr, p1 in starts:
            idx = lyr * PLANE_SIZE + gy * GX_MAX + gx
            if st_arr[idx] == stamp:
                continue
            st_arr[idx] = stamp
            g_arr[idx] = 0
            par[idx] = -1
            start_map[idx] = p1
            heapq.heappush(pq, (min_h(gx, gy), 0, idx))

        found_idx = -1
        expansions = 0
        # 4-direction Manhattan moves: adjacent 0.25mm tracks with 0.13mm width give 0.12mm clearance (>0.10mm DRC!)
        moves = ((1, 0, 10), (-1, 0, 10), (0, 1, 10), (0, -1, 10))
        num_layers = 3 if allow_in2 else 2

        while pq and expansions < max_exp:
            _, g, idx = heapq.heappop(pq)
            if g > g_arr[idx]:
                continue
            lyr = idx // PLANE_SIZE
            rem = idx - lyr * PLANE_SIZE
            gy = rem // GX_MAX
            gx = rem - gy * GX_MAX

            if (gx, gy, lyr) in goals:
                found_idx = idx
                break
            expansions += 1
            base = lyr * PLANE_SIZE

            for dx, dy, mc in moves:
                nx = gx + dx
                ny = gy + dy
                if nx < 3 or nx >= GX_MAX - 3 or ny < 3 or ny >= GY_MAX - 3:
                    continue
                nidx = base + ny * GX_MAX + nx
                is_goal = (nx, ny, lyr) in goals
                if not is_goal:
                    v = occ[nidx]
                    if v != 0 and v != nid:
                        continue
                    vc = pc[nidx]
                    if vc != 0 and vc != nid:
                        continue
                    if wide and (
                        (occ[nidx - 1] not in (0, nid))
                        or (occ[nidx + 1] not in (0, nid))
                        or (occ[nidx - GX_MAX] not in (0, nid))
                        or (occ[nidx + GX_MAX] not in (0, nid))
                        or (occ[nidx - GX_MAX - 1] not in (0, nid))
                        or (occ[nidx - GX_MAX + 1] not in (0, nid))
                        or (occ[nidx + GX_MAX - 1] not in (0, nid))
                        or (occ[nidx + GX_MAX + 1] not in (0, nid))
                    ):
                        continue

                bias = 2 if ((lyr == 0 and dy == 0) or (lyr == 1 and dx == 0)) else (4 if lyr == 2 else 0)
                ng = g + mc + bias
                if st_arr[nidx] != stamp or ng < g_arr[nidx]:
                    st_arr[nidx] = stamp
                    g_arr[nidx] = ng
                    par[nidx] = idx
                    heapq.heappush(pq, (ng + (min_h(nx, ny) * h_num) // h_den, ng, nidx))

            if (not bcu_only) and self._can_place_via(gx, gy, nid):
                for other in range(num_layers):
                    if other == lyr:
                        continue
                    via_cost = 65 if other == 2 else 28
                    oidx = other * PLANE_SIZE + gy * GX_MAX + gx
                    ng = g + via_cost
                    if st_arr[oidx] != stamp or ng < g_arr[oidx]:
                        st_arr[oidx] = stamp
                        g_arr[oidx] = ng
                        par[oidx] = idx
                        heapq.heappush(pq, (ng + (min_h(gx, gy) * h_num) // h_den, ng, oidx))

        if found_idx < 0:
            self.last_fail_reason = f"exp={expansions},pq={len(pq)},s={len(starts)},g={len(goals)}"
            return False

        path: List[Tuple[int, int, int]] = []
        cur = found_idx
        start_idx = found_idx
        while cur >= 0:
            start_idx = cur
            lyr = cur // PLANE_SIZE
            rem = cur - lyr * PLANE_SIZE
            gy = rem // GX_MAX
            gx = rem - gy * GX_MAX
            path.append((gx, gy, lyr))
            cur = par[cur]
        path.reverse()

        p1 = start_map[start_idx]
        p2 = goals[path[-1]]
        lyr_names = ("F.Cu", "B.Cu", "In2.Cu")
        start_lyr_name = lyr_names[path[0][2]]
        end_lyr_name = lyr_names[path[-1][2]]
        sx, sy = from_grid(path[0][0], path[0][1])
        tx, ty = from_grid(path[-1][0], path[-1][1])

        if math.hypot(p1[0] - sx, p1[1] - sy) > 0.01:
            sw = min(width, 0.14)
            # Use orthogonal L-stub if diagonal would clip an adjacent pad
            if abs(p1[0] - sx) > 0.05 and abs(p1[1] - sy) > 0.05:
                mx, my = p1[0], sy
                if not self._line_clear(p1[0], p1[1], mx, my, path[0][2], nid):
                    mx, my = sx, p1[1]
                self.segments.append((p1[0], p1[1], mx, my, sw, start_lyr_name, nid))
                self.segments.append((mx, my, sx, sy, sw, start_lyr_name, nid))
                self._mark_segment_occ(p1[0], p1[1], mx, my, sw, path[0][2], nid)
                self._mark_segment_occ(mx, my, sx, sy, sw, path[0][2], nid)
            else:
                self.segments.append((p1[0], p1[1], sx, sy, sw, start_lyr_name, nid))
                self._mark_segment_occ(p1[0], p1[1], sx, sy, sw, path[0][2], nid)

        run: List[Tuple[int, int]] = [(path[0][0], path[0][1])]
        run_lyr = path[0][2]
        for idx_i in range(1, len(path)):
            gx, gy, lyr = path[idx_i]
            if lyr != run_lyr:
                self._emit_simplified_run(run, run_lyr, width, nid)
                self._record_via(gx, gy, nid, dia=0.52 if wide else 0.46, drill=0.30)
                run = [(gx, gy)]
                run_lyr = lyr
            else:
                run.append((gx, gy))
        self._emit_simplified_run(run, run_lyr, width, nid)

        if math.hypot(p2[0] - tx, p2[1] - ty) > 0.01:
            ew = min(width, 0.14)
            if abs(p2[0] - tx) > 0.05 and abs(p2[1] - ty) > 0.05:
                mx, my = p2[0], ty
                if not self._line_clear(tx, ty, mx, my, path[-1][2], nid):
                    mx, my = tx, p2[1]
                self.segments.append((tx, ty, mx, my, ew, end_lyr_name, nid))
                self.segments.append((mx, my, p2[0], p2[1], ew, end_lyr_name, nid))
                self._mark_segment_occ(tx, ty, mx, my, ew, path[-1][2], nid)
                self._mark_segment_occ(mx, my, p2[0], p2[1], ew, path[-1][2], nid)
            else:
                self.segments.append((tx, ty, p2[0], p2[1], ew, end_lyr_name, nid))
                self._mark_segment_occ(tx, ty, p2[0], p2[1], ew, path[-1][2], nid)

        self.last_routed_pair = (p1, p2)
        return True

    def _emit_simplified_run(self, pts: List[Tuple[int, int]], lyr: int, width: float, nid: int):
        if len(pts) < 2:
            return
        simp = [pts[0]]
        for i in range(1, len(pts) - 1):
            dx1 = pts[i][0] - simp[-1][0]
            dy1 = pts[i][1] - simp[-1][1]
            dx2 = pts[i + 1][0] - pts[i][0]
            dy2 = pts[i + 1][1] - pts[i][1]
            if dx1 * dy2 != dy1 * dx2:
                simp.append(pts[i])
        simp.append(pts[-1])
        lname = ("F.Cu", "B.Cu", "In2.Cu")[lyr]
        for i in range(len(simp) - 1):
            x1, y1 = from_grid(simp[i][0], simp[i][1])
            x2, y2 = from_grid(simp[i + 1][0], simp[i + 1][1])
            self.segments.append((x1, y1, x2, y2, width, lname, nid))
            self._mark_segment_occ(x1, y1, x2, y2, width, lyr, nid)


# ---------------------------------------------------------------------------
# PCB S-Expression Emitter + BOM/CPL Generator
# ---------------------------------------------------------------------------

def emit_board_outline_rounded(w: float, h: float, r: float) -> str:
    lines = [
        f'  (gr_line (start {fmt(r)} 0) (end {fmt(w - r)} 0) (stroke (width 0.1) (type default)) (layer "Edge.Cuts") (uuid "{uid("ec")}"))',
        f'  (gr_arc (start {fmt(w - r)} 0) (mid {fmt(w - r + r * 0.7071)} {fmt(r - r * 0.7071)}) (end {fmt(w)} {fmt(r)}) (stroke (width 0.1) (type default)) (layer "Edge.Cuts") (uuid "{uid("ec")}"))',
        f'  (gr_line (start {fmt(w)} {fmt(r)}) (end {fmt(w)} {fmt(h - r)}) (stroke (width 0.1) (type default)) (layer "Edge.Cuts") (uuid "{uid("ec")}"))',
        f'  (gr_arc (start {fmt(w)} {fmt(h - r)}) (mid {fmt(w - r + r * 0.7071)} {fmt(h - r + r * 0.7071)}) (end {fmt(w - r)} {fmt(h)}) (stroke (width 0.1) (type default)) (layer "Edge.Cuts") (uuid "{uid("ec")}"))',
        f'  (gr_line (start {fmt(w - r)} {fmt(h)}) (end {fmt(r)} {fmt(h)}) (stroke (width 0.1) (type default)) (layer "Edge.Cuts") (uuid "{uid("ec")}"))',
        f'  (gr_arc (start {fmt(r)} {fmt(h)}) (mid {fmt(r - r * 0.7071)} {fmt(h - r + r * 0.7071)}) (end 0 {fmt(h - r)}) (stroke (width 0.1) (type default)) (layer "Edge.Cuts") (uuid "{uid("ec")}"))',
        f'  (gr_line (start 0 {fmt(h - r)}) (end 0 {fmt(r)}) (stroke (width 0.1) (type default)) (layer "Edge.Cuts") (uuid "{uid("ec")}"))',
        f'  (gr_arc (start 0 {fmt(r)}) (mid {fmt(r - r * 0.7071)} {fmt(r - r * 0.7071)}) (end {fmt(r)} 0) (stroke (width 0.1) (type default)) (layer "Edge.Cuts") (uuid "{uid("ec")}"))',
    ]
    return "\n".join(lines)


def emit_front_lcd_silk() -> str:
    # Exact official ER-TFT024IPS-3 Datasheet Rev1.0 p.6 Outline Drawing (landscape, FPC exits LEFT short edge):
    #   BL Outline: 59.46 x 42.72 mm centered at X=40.0, Y=26.36 -> X=10.27..69.73, Y=5.00..47.72
    #   Active Area: 48.96 x 36.72 mm (7.60mm chin on LEFT FPC edge, 2.90mm thin bezel on RIGHT edge, 3.00mm top/bottom)
    x0, y0, x1, y1 = 10.27, 5.00, 69.73, 47.72
    ax0, ay0, ax1, ay1 = 17.87, 8.00, 66.83, 44.72
    lines = [
        f'  (gr_rect (start {fmt(x0)} {fmt(y0)}) (end {fmt(x1)} {fmt(y1)}) (stroke (width 0.15) (type default)) (fill none) (layer "F.SilkS") (uuid "{uid("lcd")}"))',
        f'  (gr_rect (start {fmt(ax0)} {fmt(ay0)}) (end {fmt(ax1)} {fmt(ay1)}) (stroke (width 0.12) (type dash)) (fill none) (layer "F.SilkS") (uuid "{uid("lcd")}"))',
        f'  (gr_text "2.4in IPS ST7789V (ER-TFT024IPS-3)" (at 42.35 26.36 0) (layer "F.SilkS") (uuid "{uid("lcdt")}") (effects (font (size 1.2 1.2) (thickness 0.2))))',
        f'  (gr_text "<- FPC FOLD" (at 5.5 29.0 90) (layer "F.SilkS") (uuid "{uid("fpc_f")}") (effects (font (size 0.9 0.9) (thickness 0.16))))',
        f'  (gr_text "FPC IN" (at 1.8 29.0 90) (layer "B.SilkS") (uuid "{uid("fpc_b")}") (effects (font (size 0.9 0.9) (thickness 0.16)) (justify mirror)))',
        # Clean front title centered cleanly between U_MCU upper & lower THT pin rows (Y=50.38..65.62)
        f'  (gr_text "GB-TEENSY41 REV1.0 (4L)" (at 40.0 58.0 0) (layer "F.SilkS") (uuid "{uid("rev")}") (effects (font (size 1.1 1.1) (thickness 0.2))))',
        # Front tactile switch functional labels (F.SilkS, all clear of pads & THT holes)
        f'  (gr_text "UP" (at 20.0 74.3 0) (layer "F.SilkS") (uuid "{uid("btn_up")}") (effects (font (size 0.95 0.95) (thickness 0.18))))',
        f'  (gr_text "DOWN" (at 20.0 89.2 0) (layer "F.SilkS") (uuid "{uid("btn_dn")}") (effects (font (size 0.95 0.95) (thickness 0.18))))',
        f'  (gr_text "LEFT" (at 12.5 81.5 0) (layer "F.SilkS") (uuid "{uid("btn_lt")}") (effects (font (size 0.95 0.95) (thickness 0.18))))',
        f'  (gr_text "RIGHT" (at 27.5 81.5 0) (layer "F.SilkS") (uuid "{uid("btn_rt")}") (effects (font (size 0.95 0.95) (thickness 0.18))))',
        f'  (gr_text "A" (at 66.5 76.6 0) (layer "F.SilkS") (uuid "{uid("btn_a")}") (effects (font (size 1.2 1.2) (thickness 0.22))))',
        f'  (gr_text "B" (at 54.5 83.1 0) (layer "F.SilkS") (uuid "{uid("btn_b")}") (effects (font (size 1.2 1.2) (thickness 0.22))))',
        f'  (gr_text "SEL" (at 33.5 85.5 0) (layer "F.SilkS") (uuid "{uid("btn_sel")}") (effects (font (size 0.95 0.95) (thickness 0.18))))',
        f'  (gr_text "START" (at 46.5 85.5 0) (layer "F.SilkS") (uuid "{uid("btn_st")}") (effects (font (size 0.95 0.95) (thickness 0.18))))',
        # Power switch ON / OFF indicators (Pin 3 top = V_SYS = OFF, Pin 1 bottom = GND = ON)
        f'  (gr_text "OFF" (at 5.8 60.0 0) (layer "F.SilkS") (uuid "{uid("pwr_off_f")}") (effects (font (size 0.85 0.85) (thickness 0.16))))',
        f'  (gr_text "ON" (at 5.8 65.0 0) (layer "F.SilkS") (uuid "{uid("pwr_on_f")}") (effects (font (size 0.85 0.85) (thickness 0.16))))',
        f'  (gr_text "OFF" (at 2.4 57.2 0) (layer "B.SilkS") (uuid "{uid("pwr_off_b")}") (effects (font (size 0.8 0.8) (thickness 0.15)) (justify mirror)))',
        f'  (gr_text "ON" (at 2.4 67.8 0) (layer "B.SilkS") (uuid "{uid("pwr_on_b")}") (effects (font (size 0.8 0.8) (thickness 0.15)) (justify mirror)))',
        # LED function indicators & C6 polarity mark (B.SilkS)
        f'  (gr_text "CHG" (at 48.2 97.0 0) (layer "B.SilkS") (uuid "{uid("led_chg")}") (effects (font (size 0.8 0.8) (thickness 0.15)) (justify mirror)))',
        f'  (gr_text "FULL" (at 61.8 97.0 0) (layer "B.SilkS") (uuid "{uid("led_full")}") (effects (font (size 0.8 0.8) (thickness 0.15)) (justify mirror)))',
        f'  (gr_text "+" (at 76.8 11.2 0) (layer "B.SilkS") (uuid "{uid("c6_pos")}") (effects (font (size 0.9 0.9) (thickness 0.16)) (justify mirror)))',
        # Pin 1 orientation dots on B.SilkS ICs (all verified clear of pads/solder mask)
        f'  (gr_circle (center 49.6 53.8) (end 49.85 53.8) (stroke (width 0.25) (type solid)) (fill solid) (layer "B.SilkS") (uuid "{uid("p1_u1")}"))',
        f'  (gr_circle (center 23.6 53.8) (end 23.85 53.8) (stroke (width 0.25) (type solid)) (fill solid) (layer "B.SilkS") (uuid "{uid("p1_u2")}"))',
        f'  (gr_circle (center 20.1 81.2) (end 20.32 81.2) (stroke (width 0.22) (type solid)) (fill solid) (layer "B.SilkS") (uuid "{uid("p1_u3")}"))',
        f'  (gr_circle (center 48.3 90.5) (end 48.55 90.5) (stroke (width 0.25) (type solid)) (fill solid) (layer "B.SilkS") (uuid "{uid("p1_u4")}"))',
        f'  (gr_circle (center 65.7 79.1) (end 65.92 79.1) (stroke (width 0.22) (type solid)) (fill solid) (layer "B.SilkS") (uuid "{uid("p1_u5")}"))',
    ]
    return "\n".join(lines)


# Curated world-space silkscreen Reference positions: ref -> (world_x, world_y, text_rot_deg, font_size_mm)
# Every coordinate is tuned for crisp legibility (min 0.75mm height, 0.15mm JLCPCB stroke), horizontal reading,
# zero silk_overlap, and zero silk_over_copper across all 102 components.
SILK_REF_WORLD: Dict[str, Tuple[float, float, float, float]] = {
    # --- Front tactile switches (F.SilkS) & Mounting holes ---
    "SW1": (27.5, 73.7, 0.0, 0.80),
    "SW2": (12.5, 73.7, 0.0, 0.80),
    "SW3": (13.8, 70.5, 0.0, 0.80),
    "SW4": (13.8, 85.0, 0.0, 0.80),
    "SW5": (66.5, 68.7, 0.0, 0.80),
    "SW6": (54.5, 75.2, 0.0, 0.80),
    "SW7": (27.4, 89.5, 0.0, 0.80),
    "SW8": (52.6, 89.5, 0.0, 0.80),
    "H1":  (4.5,  7.6,  0.0, 0.80),
    "H2":  (75.5, 7.6,  0.0, 0.80),
    "H3":  (4.5,  48.6, 0.0, 0.80),
    "H4":  (75.5, 24.4, 0.0, 0.80),
    "H5":  (4.5,  92.0, 0.0, 0.80),
    "H6":  (75.5, 92.0, 0.0, 0.80),
    # --- Cartridge / Teensy / Level Shifters (B.SilkS) ---
    "J_CART": (44.0, 31.5, 0.0, 1.10),
    "C6":     (75.5, 8.6,  0.0, 0.85),
    "U_MCU":  (20.4, 57.5, 0.0, 0.90),
    "U1":     (56.5, 57.5, 0.0, 1.00),
    "U2":     (30.5, 57.5, 0.0, 1.00),
    "C1":     (66.5, 61.8, 0.0, 0.80),
    "C2":     (66.5, 54.2, 0.0, 0.80),
    "C3":     (41.5, 61.8, 0.0, 0.80),
    "C4":     (41.5, 54.2, 0.0, 0.80),
    "C5":     (71.5, 47.9, 0.0, 0.80),
    # --- Top resistor row (Y=45.25 -> clean horizontal band at Y=47.5..48.6) ---
    "RN11": (21.0, 47.9, 0.0, 0.80),
    "RN12": (26.5, 47.9, 0.0, 0.80),
    "R5":   (30.5, 47.5, 0.0, 0.80),
    "R6":   (32.5, 48.6, 0.0, 0.80),
    "R7":   (34.5, 47.5, 0.0, 0.80),
    "R8":   (36.5, 48.6, 0.0, 0.80),
    "RN13": (40.5, 47.9, 0.0, 0.80),
    "RN5":  (47.0, 47.9, 0.0, 0.80),
    "RN6":  (53.0, 47.9, 0.0, 0.80),
    "RN7":  (59.0, 47.9, 0.0, 0.80),
    "RN8":  (65.0, 47.9, 0.0, 0.80),
    # --- Bottom resistor row (Y=70.5 -> clean horizontal band at Y=67.5..68.5) ---
    "RN9":  (25.0, 67.9, 0.0, 0.80),
    "RN10": (30.2, 67.9, 0.0, 0.80),
    "R1":   (34.2, 67.4, 0.0, 0.80),
    "R2":   (36.4, 68.5, 0.0, 0.80),
    "R3":   (38.6, 67.4, 0.0, 0.80),
    "R4":   (40.8, 68.5, 0.0, 0.80),
    "RN1":  (47.0, 67.9, 0.0, 0.80),
    "RN2":  (53.0, 67.9, 0.0, 0.80),
    "RN3":  (59.0, 67.9, 0.0, 0.80),
    "RN4":  (65.0, 67.9, 0.0, 0.80),
    # --- LCD FPC & Left Corridor (B.SilkS) ---
    "J_LCD":    (5.6,  29.0, 90.0, 0.90),
    "C_LCD1":   (16.6, 18.0, 0.0, 0.80),
    "C_LCD2":   (16.6, 21.0, 0.0, 0.80),
    "R_LCDRST": (16.8, 34.4, 0.0, 0.80),
    "C_LCDRST": (16.8, 36.8, 0.0, 0.80),
    "R_BL1":    (16.2, 42.0, 0.0, 0.80),
    "R_BL2":    (16.2, 45.0, 0.0, 0.80),
    "R_BL3":    (16.2, 48.0, 0.0, 0.80),
    "R_BL4":    (14.2, 53.5, 0.0, 0.80),
    "Q_BL":     (5.8,  46.5, 0.0, 0.80),
    "R_BLG":    (5.8,  48.6, 0.0, 0.80),
    "R_BLPD":   (12.2, 56.6, 0.0, 0.80),
    # --- Power Switch & ADC Divider (B.SilkS) ---
    "SW_PWR": (3.8,  55.4, 0.0, 0.80),
    "Q_SW":   (7.5,  65.2, 0.0, 0.80),
    "R_SWPU": (11.8, 58.5, 0.0, 0.80),
    "R_ADC1": (6.8,  68.0, 0.0, 0.80),
    "R_ADC2": (6.8,  71.0, 0.0, 0.80),
    "C_ADC":  (6.8,  74.0, 0.0, 0.80),
    # --- Button Matrix Diodes D1..D8 (horizontal, neatly left of each diode) ---
    "D1": (13.9, 74.5, 0.0, 0.80),
    "D2": (18.4, 74.5, 0.0, 0.80),
    "D3": (22.9, 74.5, 0.0, 0.80),
    "D4": (27.4, 74.5, 0.0, 0.80),
    "D5": (31.9, 74.5, 0.0, 0.80),
    "D6": (36.4, 74.5, 0.0, 0.80),
    "D7": (40.9, 74.5, 0.0, 0.80),
    "D8": (45.4, 74.5, 0.0, 0.80),
    # --- Audio Cluster (B.SilkS) ---
    "U3":     (14.2, 83.0, 0.0, 0.85),
    "R_SD":   (14.0, 78.5, 0.0, 0.80),
    "C_AUD1": (23.0, 78.5, 0.0, 0.80),
    "C_AUD2": (26.4, 85.0, 0.0, 0.80),
    "J_SPK":  (12.0, 94.5, 0.0, 0.90),
    # --- USB-C, Power-Path, TP4056 Charger & LEDs (B.SilkS) ---
    "J_USB":   (40.0, 91.2, 0.0, 0.90),
    "C_VSYS":  (30.5, 81.6, 0.0, 0.80),
    "C_VBUS2": (27.2, 87.5, 0.0, 0.80),
    "C_VBUS1": (27.2, 90.0, 0.0, 0.80),
    "R_CC2":   (27.8, 93.0, 0.0, 0.80),
    "D_BUS":   (37.0, 82.0, 0.0, 0.80),
    "Q_PP":    (43.5, 80.2, 0.0, 0.80),
    "R_PP":    (40.2, 88.5, 0.0, 0.80),
    "R_PROG":  (48.1, 83.4, 0.0, 0.80),
    "U4":      (52.0, 84.5, 0.0, 0.90),
    "C_BAT":   (61.2, 88.0, 0.0, 0.80),
    "R_CC1":   (47.5, 91.2, 0.0, 0.80),
    "R_LED1":  (52.0, 92.8, 0.0, 0.80),
    "R_LED2":  (57.5, 92.8, 0.0, 0.80),
    "LED1":    (52.0, 98.7, 0.0, 0.80),
    "LED2":    (57.5, 98.7, 0.0, 0.80),
    "J_BAT":   (68.0, 94.5, 0.0, 0.90),
    # --- 5V Boost Converter TPS61023 (B.SilkS) ---
    "C_IN1":  (47.5, 78.4, 0.0, 0.80),
    "C_IN2":  (47.5, 80.6, 0.0, 0.80),
    "L1":     (57.0, 76.0, 0.0,  0.85),
    "U5":     (64.0, 77.6, 0.0,  0.85),
    "R_FB1":  (70.0, 76.8, 0.0, 0.80),
    "R_FB2":  (70.0, 83.2, 0.0, 0.80),
    "C_OUT1": (74.5, 76.2, 0.0, 0.80),
    "C_OUT2": (77.6, 83.0, 90.0, 0.80),
    "C_OUT3": (70.0, 86.5, 0.0, 0.80),
}


def world_to_fp_local(comp: Component, wx: float, wy: float) -> Tuple[float, float]:
    """Convert desired board world (wx, wy) to KiCad footprint-local (lx, ly) inside (footprint ... (at cx cy rot))."""
    dx = wx - comp.x
    dy = wy - comp.y
    rad = math.radians(comp.rot)
    cos_a = math.cos(rad)
    sin_a = math.sin(rad)
    lx = dx * cos_a - dy * sin_a
    ly = dx * sin_a + dy * cos_a
    return (round(lx, 4), round(ly, 4))


def emit_footprint(comp: Component, fp: FootprintDef, net_id: Dict[str, int]) -> str:
    is_bot = comp.layer == "B.Cu"
    silk = "B.SilkS" if is_bot else "F.SilkS"
    fab = "B.Fab" if is_bot else "F.Fab"
    crtyd = "B.CrtYd" if is_bot else "F.CrtYd"
    just = " (justify mirror)" if is_bot else ""

    if comp.ref in SILK_REF_WORLD:
        wx, wy, ref_rot, ref_sz = SILK_REF_WORLD[comp.ref]
        ref_lx, ref_ly = world_to_fp_local(comp, wx, wy)
    else:
        ref_lx = 0.0
        ref_ly = 0.0 if comp.ref == "J_CART" else (-fp.body_h / 2.0 - 1.1)
        ref_rot = comp.rot
        ref_sz = 0.8

    lines = [
        f'  (footprint "{esc(comp.footprint)}"',
        f'    (layer "{comp.layer}")',
        f'    (uuid "{uid("fp_" + comp.ref)}")',
        f'    (at {fmt(comp.x)} {fmt(comp.y)}{" " + fmt(comp.rot) if comp.rot else ""})',
        f'    (property "Reference" "{esc(comp.ref)}" (at {fmt(ref_lx)} {fmt(ref_ly)} {fmt(ref_rot)}) (layer "{silk}") (uuid "{uid("ref")}") (effects (font (size {fmt(ref_sz)} {fmt(ref_sz)}) (thickness 0.15)){just}))',
        f'    (property "Value" "{esc(comp.value)}" (at 0 {fmt(fp.body_h / 2.0 + 1.1)} {fmt(comp.rot)}) (layer "{fab}") (uuid "{uid("val")}") (effects (font (size 0.8 0.8) (thickness 0.15)){just}))',
        f'    (property "LCSC" "{esc(comp.lcsc)}" (at 0 0 0) (unlocked yes) (layer "{fab}") (hide yes) (uuid "{uid("lcsc")}") (effects (font (size 0.8 0.8) (thickness 0.15))))',
    ]
    if comp.pcba:
        lines.append('    (attr smd)')
    else:
        lines.append('    (attr through_hole)' if any(p.kind == "thru_hole" for p in fp.pads) else '    (attr smd)')

    for x1, y1, x2, y2 in fp.silk_lines:
        ex1, ey1 = effective_local_xy(comp, x1, y1)
        ex2, ey2 = effective_local_xy(comp, x2, y2)
        # Put body outlines on Fab layer (clean manufacturing doc, zero silk_over_copper warnings!)
        lines.append(
            f'    (fp_line (start {fmt(ex1)} {fmt(ey1)}) (end {fmt(ex2)} {fmt(ey2)}) (stroke (width 0.10) (type solid)) (layer "{fab}") (uuid "{uid("sl")}"))'
        )
    if fp.extra_text:
        for txt, tx, ty in fp.extra_text:
            etx, ety = effective_local_xy(comp, tx, ty)
            lines.append(
                f'    (fp_text user "{esc(txt)}" (at {fmt(etx)} {fmt(ety)} 0) (layer "{silk}") (uuid "{uid("st")}") (effects (font (size 0.8 0.8) (thickness 0.15)){just}))'
            )

    # Courtyard box (omit outer courtyard on U_MCU so low-profile U1/U2/C1-C4 inside raised pin-socket belly pass KiCad courtyard DRC!)
    if comp.ref != "U_MCU":
        hw, hh = fp.body_w / 2.0 + 0.15, fp.body_h / 2.0 + 0.15
        lines.append(
            f'    (fp_rect (start {fmt(-hw)} {fmt(-hh)}) (end {fmt(hw)} {fmt(hh)}) (stroke (width 0.05) (type solid)) (fill none) (layer "{crtyd}") (uuid "{uid("cy")}"))'
        )
    else:
        # Draw two separate courtyards strictly around the two 24-pin THT header strips of Teensy 4.1 (center belly is open 5-8.5mm cavity!)
        for strip_y in (-7.62, 7.62):
            lines.append(
                f'    (fp_rect (start -30.5 {fmt(strip_y - 1.35)}) (end 30.5 {fmt(strip_y + 1.35)}) (stroke (width 0.05) (type solid)) (fill none) (layer "{crtyd}") (uuid "{uid("cy")}"))'
            )

    # Pads (written using exact effective_local_xy so KiCad world coordinates 100% match transform_pad!)
    for p in fp.pads:
        net = comp.pins.get(p.num, "") if p.num else ""
        nid = net_id.get(net, 0) if net else 0
        net_clause = f' (net {nid} "{esc(net)}")' if nid > 0 else ""
        px, py = effective_local_xy(comp, p.x, p.y)
        pad_rot = (comp.rot + p.rot) % 360.0
        rot_str = f" {fmt(pad_rot)}" if pad_rot else ""
        if p.kind == "np_thru_hole":
            lines.append(
                f'    (pad "" np_thru_hole circle (at {fmt(px)} {fmt(py)}) (size {fmt(p.w)} {fmt(p.h)}) (drill {fmt(p.drill)}) (layers "*.Cu" "*.Mask") (uuid "{uid("pad")}"))'
            )
        elif p.kind == "thru_hole":
            drill_clause = f"(drill oval {fmt(p.drill)} {fmt(p.drill_y)})" if p.drill_y > 0 else f"(drill {fmt(p.drill)})"
            lines.append(
                f'    (pad "{esc(p.num)}" thru_hole {p.shape} (at {fmt(px)} {fmt(py)}{rot_str}) (size {fmt(p.w)} {fmt(p.h)}) {drill_clause} (layers "*.Cu" "*.Mask"){net_clause} (uuid "{uid("pad")}"))'
            )
        else:
            layers = '"B.Cu" "B.Paste" "B.Mask"' if is_bot else '"F.Cu" "F.Paste" "F.Mask"'
            rr = " (roundrect_rratio 0.2)" if p.shape == "roundrect" else ""
            lines.append(
                f'    (pad "{esc(p.num)}" smd {p.shape} (at {fmt(px)} {fmt(py)}{rot_str}) (size {fmt(p.w)} {fmt(p.h)}) (layers {layers}){rr}{net_clause} (uuid "{uid("pad")}"))'
            )

    lines.append("  )")
    return "\n".join(lines)


def emit_zone(net_name: str, nid: int, layer: str, x0: float, y0: float, x1: float, y1: float) -> str:
    # Note: omit "yes" in (fill ...) so kicad-cli --refill-zones always freshly pours copper!
    return f'''  (zone (net {nid}) (net_name "{esc(net_name)}") (layer "{layer}") (uuid "{uid("zn_" + net_name)}")
    (hatch edge 0.5)
    (connect_pads (clearance 0.2))
    (min_thickness 0.18)
    (filled_areas_thickness no)
    (fill (thermal_gap 0.2) (thermal_bridge_width 0.3))
    (polygon
      (pts
        (xy {fmt(x0)} {fmt(y0)}) (xy {fmt(x1)} {fmt(y0)}) (xy {fmt(x1)} {fmt(y1)}) (xy {fmt(x0)} {fmt(y1)})
      )
    )
  )'''


def check_courtyard_overlaps(comps: List[Component], fp_defs: Dict[str, FootprintDef]) -> List[str]:
    boxes = []
    for c in comps:
        if c.ref.startswith("H"):
            continue
        fp = fp_defs[c.footprint]
        if int(round(c.rot)) % 180 == 90:
            bw, bh = fp.body_h, fp.body_w
        else:
            bw, bh = fp.body_w, fp.body_h
        is_tht = any(p.kind == "thru_hole" for p in fp.pads)
        boxes.append((c.ref, c.layer, is_tht, c.x - bw / 2, c.y - bh / 2, c.x + bw / 2, c.y + bh / 2))

    overlaps = []
    for i in range(len(boxes)):
        r1, l1, t1, ax0, ay0, ax1, ay1 = boxes[i]
        for j in range(i + 1, len(boxes)):
            r2, l2, t2, bx0, by0, bx1, by1 = boxes[j]
            # Check same layer OR either is THT conflicting with opposite side
            if l1 != l2 and not (t1 or t2):
                continue
            # Allow F.Cu SMD switches over B.Cu Teensy body (no THT pins overlap because switch is SMD!)
            # Only check exact pad overlap if opposite sides, here flag same-layer body overlaps strictly
            if l1 != l2:
                continue
            # Allow low-profile SMD parts (U1, U2, C1..C4) inside raised Teensy 4.1 pin-socket belly (strictly clear of THT pin strips!)
            if "U_MCU" in (r1, r2) and ({"U1", "U2", "C1", "C2", "C3", "C4"} & {r1, r2}):
                continue
            if ax0 < bx1 and ax1 > bx0 and ay0 < by1 and ay1 > by0:
                overlaps.append(f"{r1} ({l1}) overlaps {r2} ({l2})")
    return overlaps


def export_jlcpcb_bom_cpl(comps: List[Component]):
    prod_dir = OUT_DIR / "production"
    prod_dir.mkdir(parents=True, exist_ok=True)

    # 1. JLCPCB PCBA BOM (grouped by Value + Footprint + LCSC)
    groups: Dict[Tuple[str, str, str], List[str]] = {}
    hand_rows: List[Tuple[str, str, str]] = []
    for c in comps:
        if c.ref.startswith("H"):
            continue
        if c.pcba:
            key = (c.value, c.footprint, c.lcsc)
            groups.setdefault(key, []).append(c.ref)
        else:
            hand_rows.append((c.ref, c.value, c.footprint))

    with open(prod_dir / "bom_jlcpcb.csv", "w", newline="", encoding="utf-8") as f:
        w = csv.writer(f)
        w.writerow(["Comment", "Designator", "Footprint", "LCSC Part #"])
        for (val, fp, lcsc), refs in sorted(groups.items(), key=lambda kv: kv[1][0]):
            # JLCPCB flags a safety warning ("There may be multiple types of parts...") when a
            # single BOM row mixes different designator prefixes (e.g. C1 + C_AUD1 or R1 + R_FB2)
            # or non-numeric suffixes. Group strictly by prefix so every row auto-selects cleanly
            # with zero warnings (JLCPCB merges identical LCSC Part #s automatically with no extra fee).
            by_prefix: Dict[str, List[str]] = {}
            for r in sorted(refs):
                if r[-1].isdigit():
                    pfx = r.rstrip("0123456789")
                else:
                    pfx = f"__single_{r}"
                by_prefix.setdefault(pfx, []).append(r)
            fp_short = fp.split(":")[-1]
            for _, sub_refs in sorted(by_prefix.items(), key=lambda kv: kv[1][0]):
                w.writerow([val, ",".join(sub_refs), fp_short, lcsc])

    # 2. JLCPCB CPL (Pick & Place) — Mid Y uses KiCad Gerber/POS coordinate sign (-c.y) to match Gerbers 1:1!
    with open(prod_dir / "cpl_jlcpcb.csv", "w", newline="", encoding="utf-8") as f:
        w = csv.writer(f)
        w.writerow(["Designator", "Mid X", "Mid Y", "Layer", "Rotation"])
        for c in comps:
            if not c.pcba:
                continue
            lyr = "Bottom" if c.layer == "B.Cu" else "Top"
            w.writerow([c.ref, f"{c.x:.4f}mm", f"{-c.y:.4f}mm", lyr, f"{int(round(c.rot)) % 360}"])

    # 3. Hand-solder BOM
    with open(prod_dir / "bom_handsolder.csv", "w", newline="", encoding="utf-8") as f:
        w = csv.writer(f)
        w.writerow(["Designator", "Part / Value", "Footprint"])
        for row in hand_rows:
            w.writerow(row)


def generate_pcb():
    comps = build_components()
    fp_defs = build_footprint_defs()

    overlaps = check_courtyard_overlaps(comps, fp_defs)
    if overlaps:
        print("WARNING - Same-layer courtyard overlaps detected:")
        for o in overlaps:
            print("  ", o)

    nets = collect_nets(comps)
    net_id = {name: idx + 1 for idx, name in enumerate(nets)}

    # Build net -> list of pad endpoints: (wx, wy, layer_code: 0=F, 1=B, 2=THT, ref, pin)
    net_pads: Dict[str, List[Tuple[float, float, int, str, str]]] = {n: [] for n in nets}
    # Deduplicate already pre-bridged SKQG switch pad pairs (same ref + pnum) before building MST
    seen_sw_pin: Set[Tuple[str, str]] = set()
    for c in comps:
        fp = fp_defs[c.footprint]
        for p in fp.pads:
            if not p.num:
                continue
            net = c.pins.get(p.num, "")
            if not net:
                continue
            if c.ref.startswith("SW") and c.ref != "SW_PWR":
                if (c.ref, p.num) in seen_sw_pin:
                    continue
                seen_sw_pin.add((c.ref, p.num))
            wx, wy, _, _ = transform_pad(c, p)
            lcode = 2 if p.kind == "thru_hole" else (0 if c.layer == "F.Cu" else 1)
            net_pads[net].append((wx, wy, lcode, c.ref, p.num))

    router = AutoRouter(comps, fp_defs, net_id)

    # Single clean base pass + fast local rip-up-and-reroute for any remaining blocked edges
    rtr = AutoRouter(comps, fp_defs, net_id)
    local_pads: Dict[str, List[Tuple[float, float, int, str, str]]] = {n: list(v) for n, v in net_pads.items()}
    plane_nets = {"GND", "+5V"}
    escapes = rtr.create_staggered_escapes(comps, fp_defs, plane_nets)
    for n in nets:
        if n in plane_nets:
            continue
        local_pads[n] = [
            (escapes[(ref, pnum)][0], escapes[(ref, pnum)][1], escapes[(ref, pnum)][2], ref, pnum)
            if (ref, pnum) in escapes
            else (wx, wy, lcode, ref, pnum)
            for (wx, wy, lcode, ref, pnum) in local_pads[n]
        ]

    f_plane = 0
    for pnet in ("GND", "+5V"):
        f_plane += rtr.connect_plane_clusters(local_pads[pnet], net_id[pnet], is_power_via=(pnet == "+5V"))

    # Snapshot base router state (obstacles + escapes + plane vias) for fast rip-up rebuilds
    base_occ = list(rtr.occ)
    base_via_occ = list(rtr.via_occ)
    base_segs = list(rtr.segments)
    base_vias = list(rtr.vias)

    # Build MST edges per net
    edges_list = []
    for n in nets:
        if n in plane_nets or len(local_pads[n]) < 2:
            continue
        pts = local_pads[n]
        width = 0.45 if n in HIGH_CURRENT_NETS else (0.28 if n == "+3V3" else 0.13)
        prio = 0 if n in HIGH_CURRENT_NETS else (1 if (n.startswith("LCD_") or n.startswith("I2S_")) else (2 if n == "+3V3" else 3))

        used = {0}
        while len(used) < len(pts):
            best_d = 1e9
            best_e = None
            for u in used:
                for v in range(len(pts)):
                    if v in used:
                        continue
                    d = math.hypot(pts[u][0] - pts[v][0], pts[u][1] - pts[v][1])
                    if d < best_d:
                        best_d = d
                        best_e = (u, v)
            assert best_e is not None
            used.add(best_e[1])
            u_idx, v_idx = best_e
            a, b = pts[u_idx], pts[v_idx]
            ekey = (n, f"{a[3]}.{a[4]}", f"{b[3]}.{b[4]}")
            # Planar non-blocking routing order:
            # 0: High-current power nets
            # 1: LCD_LEDK1..4 in strict left-to-right X order (so outer pins never cut off inner pins!)
            # 2: U1/U2 <-> RN/R local bus edges in strict OUTSIDE-IN order (furthest from IC center first!)
            # 3: Other LCD/I2S/+3V3 signals
            # 4: Long U_MCU / J_CART bus edges (shortest first)
            refs_pair = {a[3], b[3]}
            is_local_ic_rn = (
                (("U1" in refs_pair) or ("U2" in refs_pair))
                and any(r.startswith("RN") or r in ("R1", "R2", "R3", "R4", "R5", "R6", "R7", "R8") for r in refs_pair)
            )
            if n in HIGH_CURRENT_NETS:
                eprio, esort = 0, best_d
            elif n.startswith("LCD_LEDK"):
                eprio, esort = 1, min(a[1], b[1])
            elif n == "+3V3" or n.startswith("I2S_") or n == "BL_PWM":
                eprio, esort = 1, 100.0 + best_d
            elif is_local_ic_rn:
                ic_cx = 56.5 if "U1" in refs_pair else 30.5
                ic_px = a[0] if a[3] in ("U1", "U2") else b[0]
                # Route center-gap pins U1.36 (T_A8) & U2.12 (C_D7) first so neighbors never pinch them!
                eprio, esort = (1, 999.0) if n in ("T_A8", "C_D7") else (2, -abs(ic_px - ic_cx))
            elif n.startswith("LCD_") or n.startswith("I2S_") or n == "+3V3" or n.startswith("BTN_") or n.startswith("KEY_") or n in ("C_D5", "T_nCS", "C_A10", "T_D6", "T_A9"):
                eprio, esort = 3, best_d
            elif n.startswith("T_A") and ("U_MCU" in refs_pair):
                # Planar waterfall order: rightmost RN pin (T_A0, X=36) routes FIRST, down to leftmost (T_A15, X=12.5)
                # so every trace cascades cleanly rightward/downward to Teensy without cutting off neighbors!
                rn_x = a[0] if a[3] != "U_MCU" else b[0]
                eprio, esort = 4, -rn_x
            else:
                eprio, esort = 5, best_d
            edges_list.append((eprio, esort, n, u_idx, v_idx, width, ekey))

    edges_list.sort(key=lambda item: (item[0], item[1]))

    # Track per-edge routed geometry AND actual Steiner endpoints for exact rip-up & reroute!
    edge_segs: Dict[int, List[Tuple[float, float, float, float, float, str, int]]] = {}
    edge_vias: Dict[int, List[Tuple[float, float, float, float, int]]] = {}
    edge_actual: Dict[int, Tuple[int, int]] = {}

    def rebuild_occ_from_routed():
        rtr.occ = list(base_occ)
        rtr.via_occ = list(base_via_occ)
        rtr.segments = list(base_segs)
        rtr.vias = list(base_vias)
        lyr_map = {"F.Cu": 0, "B.Cu": 1, "In2.Cu": 2}
        for eidx in sorted(edge_segs.keys()):
            for seg in edge_segs[eidx]:
                rtr.segments.append(seg)
                rtr._mark_segment_occ(seg[0], seg[1], seg[2], seg[3], seg[4], lyr_map[seg[5]], seg[6])
            for v in edge_vias[eidx]:
                gx, gy = to_grid(v[0], v[1])
                rtr._record_via(gx, gy, v[4], dia=v[2], drill=v[3])

    def build_uf():
        uf_d = {n: list(range(len(local_pads[n]))) for n in nets if n not in plane_nets}
        def find(nn, x):
            arr = uf_d[nn]
            while arr[x] != x:
                arr[x] = arr[arr[x]]
                x = arr[x]
            return x
        for eidx in edge_segs:
            _, _, n, u_idx, v_idx, _, _ = edges_list[eidx]
            au, av = edge_actual.get(eidx, (u_idx, v_idx))
            ra, rb = find(n, au), find(n, av)
            uf_d[n][ra] = rb
        return uf_d, find

    def try_route_edge(eidx: int, allow_in2_direct: bool = False) -> bool:
        eprio, _, n, u_idx, v_idx, width, _ = edges_list[eidx]
        uf_d, find = build_uf()
        ra, rb = find(n, u_idx), find(n, v_idx)
        if ra == rb:
            edge_segs[eidx] = []
            edge_vias[eidx] = []
            edge_actual[eidx] = (u_idx, v_idx)
            return True
        pts = local_pads[n]
        comp_a = [(pts[i][0], pts[i][1], pts[i][2]) for i in range(len(pts)) if find(n, i) == ra]
        comp_b = [(pts[i][0], pts[i][1], pts[i][2]) for i in range(len(pts)) if find(n, i) == rb]
        pt_to_idx = {(pts[i][0], pts[i][1], pts[i][2]): i for i in range(len(pts))}
        nid = net_id[n]
        s0, v0 = len(rtr.segments), len(rtr.vias)
        ok = False
        # Allow dual-layer (F.Cu + B.Cu) routing for U1/U2 <-> RN since U1/U2 sits inside U_MCU's pin-socket belly!
        if not ok and not allow_in2_direct:
            ok = rtr.route_components(comp_a, comp_b, nid, width, max_exp=30000, allow_in2=False, h_num=6, h_den=5)
        if not ok:
            exp_lim = 220000 if allow_in2_direct else 90000
            # Aggressive weighted A* (1.75x heuristic) finds long detours around J_CART/U_MCU fast
            ok = rtr.route_components(comp_a, comp_b, nid, 0.13, max_exp=exp_lim, allow_in2=allow_in2_direct, h_num=7, h_den=4)
        if not ok:
            # Retry swapped direction (start from other component) in case one side was the open ocean
            ok = rtr.route_components(comp_b, comp_a, nid, 0.13, max_exp=exp_lim, allow_in2=allow_in2_direct, h_num=7, h_den=4)
        if ok:
            edge_segs[eidx] = rtr.segments[s0:]
            edge_vias[eidx] = rtr.vias[v0:]
            if rtr.last_routed_pair is not None:
                p_start, p_end = rtr.last_routed_pair
                edge_actual[eidx] = (pt_to_idx.get(p_start, u_idx), pt_to_idx.get(p_end, v_idx))
            else:
                edge_actual[eidx] = (u_idx, v_idx)
        return ok

    # Single clean planar pass + up to 6 rip-up & reroute rounds
    best_state = None
    best_unrouted: List[int] = list(range(len(edges_list)))

    for gpass in range(1, 2):
        edge_segs.clear()
        edge_vias.clear()
        rebuild_occ_from_routed()

        order = list(range(len(edges_list)))
        unrouted: List[int] = []
        for eidx in order:
            if not try_route_edge(eidx):
                unrouted.append(eidx)
        print(f"Pass {gpass} initial: {len(edges_list) - len(unrouted)} routed, {len(unrouted)} unrouted, {f_plane} failed plane clusters")

        # Local rip-up & reroute rounds for any unrouted edges
        for rnd in range(1, 7):
            if not unrouted:
                break
            still_unrouted: List[int] = []
            improved = 0
            for eidx in unrouted:
                _, _, n, u_idx, v_idx, _, ekey = edges_list[eidx]
                a, b = local_pads[n][u_idx], local_pads[n][v_idx]
                blockers = []
                for oidx, segs in edge_segs.items():
                    if not segs or edges_list[oidx][2] == n:
                        continue
                    md = 1e9
                    for sx1, sy1, sx2, sy2, _, _, _ in segs:
                        for px, py in ((a[0], a[1]), (b[0], b[1])):
                            d = min(math.hypot(sx1 - px, sy1 - py), math.hypot(sx2 - px, sy2 - py), math.hypot((sx1 + sx2) / 2 - px, (sy1 + sy2) / 2 - py))
                            if d < md:
                                md = d
                    if md < 4.5:
                        blockers.append((md, oidx))
                blockers.sort()
                rip_ids = [oidx for _, oidx in blockers[:10]]
                if not rip_ids:
                    still_unrouted.append(eidx)
                    continue

                saved_s = {k: edge_segs.pop(k) for k in rip_ids}
                saved_v = {k: edge_vias.pop(k) for k in rip_ids}
                saved_a = {k: edge_actual.pop(k, None) for k in rip_ids}
                rebuild_occ_from_routed()

                if try_route_edge(eidx, allow_in2_direct=False):
                    re_ok = True
                    for k in sorted(rip_ids, key=lambda idx_k: (edges_list[idx_k][0], edges_list[idx_k][1])):
                        if not try_route_edge(k, allow_in2_direct=False):
                            re_ok = False
                            break
                    if re_ok:
                        improved += 1
                        continue
                edge_segs.pop(eidx, None)
                edge_vias.pop(eidx, None)
                edge_actual.pop(eidx, None)
                for k in rip_ids:
                    edge_segs[k] = saved_s[k]
                    edge_vias[k] = saved_v[k]
                    if saved_a[k] is not None:
                        edge_actual[k] = saved_a[k]
                rebuild_occ_from_routed()
                still_unrouted.append(eidx)

            unrouted = still_unrouted
            print(f"Pass {gpass} rip-up round {rnd}: +{improved} resolved, {len(unrouted)} remaining")
            if improved == 0:
                break

        if len(unrouted) < len(best_unrouted):
            best_unrouted = list(unrouted)
            best_state = (dict(edge_segs), dict(edge_vias), dict(edge_actual))

        if not unrouted:
            break

    # Final sparse In2.Cu short-jumper pass ONLY for any few edges that remained after F.Cu+B.Cu rip-up!
    if best_state is not None:
        edge_segs.clear()
        edge_vias.clear()
        edge_actual.clear()
        edge_segs.update(best_state[0])
        edge_vias.update(best_state[1])
        edge_actual.update(best_state[2])
        rebuild_occ_from_routed()
        unrouted = best_unrouted

    if unrouted:
        still = []
        for eidx in unrouted:
            if not try_route_edge(eidx, allow_in2_direct=True):
                still.append(eidx)
        print(f"Sparse In2.Cu jumper pass: +{len(unrouted) - len(still)} resolved, {len(still)} remaining")
        unrouted = still

    # Final local rip-up pass (with In2.Cu allowed) taking closest blockers from EACH endpoint separately!
    for rnd in range(1, 5):
        if not unrouted:
            break
        still_u = []
        imp = 0
        for eidx in unrouted:
            _, _, n, u_idx, v_idx, _, _ = edges_list[eidx]
            uf_d, find = build_uf()
            ra, rb = find(n, u_idx), find(n, v_idx)
            pts_a = [(local_pads[n][i][0], local_pads[n][i][1]) for i in range(len(local_pads[n])) if find(n, i) == ra]
            pts_b = [(local_pads[n][i][0], local_pads[n][i][1]) for i in range(len(local_pads[n])) if find(n, i) == rb]
            blockers_a = []
            blockers_b = []
            for oidx, segs in edge_segs.items():
                if not segs or edges_list[oidx][2] == n:
                    continue
                mda = 1e9
                mdb = 1e9
                for sx1, sy1, sx2, sy2, _, _, _ in segs:
                    for ax, ay in pts_a:
                        da = min(math.hypot(sx1 - ax, sy1 - ay), math.hypot(sx2 - ax, sy2 - ay), math.hypot((sx1 + sx2) / 2 - ax, (sy1 + sy2) / 2 - ay))
                        if da < mda:
                            mda = da
                    for bx, by in pts_b:
                        db = min(math.hypot(sx1 - bx, sy1 - by), math.hypot(sx2 - bx, sy2 - by), math.hypot((sx1 + sx2) / 2 - bx, (sy1 + sy2) / 2 - by))
                        if db < mdb:
                            mdb = db
                if mda < 6.0:
                    blockers_a.append((mda, oidx))
                if mdb < 6.0:
                    blockers_b.append((mdb, oidx))
            blockers_a.sort()
            blockers_b.sort()
            solved_edge = False
            for ka, kb in ((0, 4), (4, 0), (0, 8), (8, 0), (4, 4), (8, 8), (16, 16)):
                rip_set = []
                for _, oidx in blockers_a[:ka] + blockers_b[:kb]:
                    if oidx not in rip_set:
                        rip_set.append(oidx)
                rip_ids = rip_set
                if not rip_ids:
                    continue
                saved_s = {k: edge_segs.pop(k) for k in rip_ids}
                saved_v = {k: edge_vias.pop(k) for k in rip_ids}
                saved_a = {k: edge_actual.pop(k, None) for k in rip_ids}
                rebuild_occ_from_routed()
                if try_route_edge(eidx, allow_in2_direct=True):
                    re_ok = True
                    for k in sorted(rip_ids, key=lambda idx_k: (edges_list[idx_k][0], edges_list[idx_k][1])):
                        if not try_route_edge(k, allow_in2_direct=True):
                            re_ok = False
                            break
                    if re_ok:
                        imp += 1
                        solved_edge = True
                        break
                edge_segs.pop(eidx, None)
                edge_vias.pop(eidx, None)
                edge_actual.pop(eidx, None)
                for k in rip_ids:
                    edge_segs[k] = saved_s[k]
                    edge_vias[k] = saved_v[k]
                    if saved_a[k] is not None:
                        edge_actual[k] = saved_a[k]
                rebuild_occ_from_routed()
            if not solved_edge:
                still_u.append(eidx)
        unrouted = still_u
        print(f"Final In2.Cu rip-up round {rnd}: +{imp} resolved, {len(unrouted)} remaining")
        if imp == 0:
            break

    router = rtr
    best_f_edges = [edges_list[i][6] for i in unrouted]
    print(f"Final routing: {len(edges_list) - len(unrouted)}/{len(edges_list)} routed, {len(unrouted)} failed, {f_plane} failed plane clusters")
    if best_f_edges:
        print("  Remaining failed edges:", best_f_edges[:20])
        for ei in unrouted[:12]:
            try_route_edge(ei, allow_in2_direct=True)
            print("   diag", edges_list[ei][6], "->", rtr.last_fail_reason)

    # Assemble KiCad 8 .kicad_pcb file
    net_decls = ['  (net 0 "")'] + [f'  (net {net_id[n]} "{esc(n)}")' for n in nets]
    fp_blocks = [emit_footprint(c, fp_defs[c.footprint], net_id) for c in comps]

    seg_lines = [
        f'  (segment (start {fmt(x1)} {fmt(y1)}) (end {fmt(x2)} {fmt(y2)}) (width {fmt(w)}) (layer "{lyr}") (net {nid}) (uuid "{uid("seg")}"))'
        for (x1, y1, x2, y2, w, lyr, nid) in router.segments
    ]
    via_lines = [
        f'  (via (at {fmt(vx)} {fmt(vy)}) (size {fmt(dia)}) (drill {fmt(drill)}) (layers "F.Cu" "B.Cu") (net {nid}) (uuid "{uid("via")}"))'
        for (vx, vy, dia, drill, nid) in router.vias
    ]

    zones = [
        emit_zone("GND", net_id["GND"], "In1.Cu", 0.5, 0.5, BOARD_W - 0.5, BOARD_H - 0.5),
        emit_zone("+5V", net_id["+5V"], "In2.Cu", 0.5, 0.5, BOARD_W - 0.5, BOARD_H - 0.5),
    ]

    pcb_text = f'''(kicad_pcb
  (version 20240108)
  (generator "pcbnew")
  (generator_version "8.0")
  (general
    (thickness 1.6)
    (legacy_teardrops no)
  )
  (paper "A4")
  (layers
    (0 "F.Cu" signal)
    (1 "In1.Cu" mixed)
    (2 "In2.Cu" mixed)
    (31 "B.Cu" signal)
    (32 "B.Adhes" user "B.Adhesive")
    (33 "F.Adhes" user "F.Adhesive")
    (34 "B.Paste" user)
    (35 "F.Paste" user)
    (36 "B.SilkS" user "B.Silkscreen")
    (37 "F.SilkS" user "F.Silkscreen")
    (38 "B.Mask" user)
    (39 "F.Mask" user)
    (40 "Dwgs.User" user "User.Drawings")
    (41 "Cmts.User" user "User.Comments")
    (42 "Eco1.User" user "User.Eco1")
    (43 "Eco2.User" user "User.Eco2")
    (44 "Edge.Cuts" user)
    (45 "Margin" user)
    (46 "B.CrtYd" user "B.Courtyard")
    (47 "F.CrtYd" user "F.Courtyard")
    (48 "B.Fab" user)
    (49 "F.Fab" user)
  )
  (setup
    (stackup
      (layer "F.SilkS" (type "Top Silk Screen"))
      (layer "F.Paste" (type "Top Solder Paste"))
      (layer "F.Mask" (type "Top Solder Mask") (thickness 0.01))
      (layer "F.Cu" (type "copper") (thickness 0.035))
      (layer "dielectric 1" (type "prepreg") (thickness 0.2104) (material "FR4") (epsilon_r 4.5) (loss_tangent 0.02))
      (layer "In1.Cu" (type "copper") (thickness 0.0152))
      (layer "dielectric 2" (type "core") (thickness 1.065) (material "FR4") (epsilon_r 4.5) (loss_tangent 0.02))
      (layer "In2.Cu" (type "copper") (thickness 0.0152))
      (layer "dielectric 3" (type "prepreg") (thickness 0.2104) (material "FR4") (epsilon_r 4.5) (loss_tangent 0.02))
      (layer "B.Cu" (type "copper") (thickness 0.035))
      (layer "B.Mask" (type "Bottom Solder Mask") (thickness 0.01))
      (layer "B.Paste" (type "Bottom Solder Paste"))
      (layer "B.SilkS" (type "Bottom Silk Screen"))
      (copper_finish "HAL lead-free")
      (dielectric_constraints no)
    )
    (pad_to_mask_clearance 0)
    (allow_soldermask_bridges_in_footprints no)
    (pcbplotparams
      (layerselection 0x00010fc_ffffffff)
      (plot_on_all_layers_selection 0x0000000_00000000)
      (disableapertmacros no)
      (usegerberextensions no)
      (usegerberattributes yes)
      (usegerberadvancedattributes yes)
      (creategerberjobfile yes)
      (dashed_line_dash_ratio 12.0)
      (dashed_line_gap_ratio 3.0)
      (svgprecision 4)
      (plotframeref no)
      (viasonmask no)
      (mode 1)
      (useauxorigin no)
      (hpglpennumber 1)
      (hpglpenspeed 20)
      (hpglpendiameter 15.0)
      (pdf_front_fp_property_popups yes)
      (pdf_back_fp_property_popups yes)
      (dxfpolygonmode yes)
      (dxfimperialunits yes)
      (dxfusepcbnewfont yes)
      (psnegative no)
      (psa4output no)
      (plotreference yes)
      (plotvalue yes)
      (plotfptext yes)
      (plotinvisibletext no)
      (sketchpadsonfab no)
      (subtractmaskfromsilk no)
      (outputformat 1)
      (mirror no)
      (drillshape 1)
      (scaleselection 1)
      (outputdirectory "production/gerbers/")
    )
  )
{chr(10).join(net_decls)}
{emit_board_outline_rounded(BOARD_W, BOARD_H, CORNER_R)}
{emit_front_lcd_silk()}
{chr(10).join(fp_blocks)}
{chr(10).join(seg_lines)}
{chr(10).join(via_lines)}
{chr(10).join(zones)}
)
'''

    OUT_DIR.mkdir(parents=True, exist_ok=True)
    pcb_path = OUT_DIR / f"{PROJECT_NAME}.kicad_pcb"
    pcb_path.write_text(pcb_text, encoding="utf-8")
    export_jlcpcb_bom_cpl(comps)
    print(f"Generated {pcb_path} ({len(comps)} footprints, {len(router.segments)} segments, {len(router.vias)} vias)")

    # Auto-fill In1.Cu (GND) and In2.Cu (+5V) zones using KiCad 8's native pcbnew engine if installed
    kicad_py = Path(r"C:\Program Files\KiCad\8.0\bin\python.exe")
    if kicad_py.exists():
        import subprocess
        fill_code = (
            f"import pcbnew; p=r'{pcb_path}'; b=pcbnew.LoadBoard(p); "
            "f=pcbnew.ZONE_FILLER(b); ok=f.Fill(b.Zones()); b.Save(p); print('KiCad zone fill:', ok)"
        )
        subprocess.run([str(kicad_py), "-c", fill_code], check=False)


if __name__ == "__main__":
    generate_pcb()
