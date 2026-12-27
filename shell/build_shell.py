"""Parametric 3D-printable FLAT-BACK handheld enclosure for Teensy 4.1 GB Emulator PCB.

Single source of truth aligned 1:1 with `pcb/design_data.py` and
`pcb/gb_teensy_handheld/production/gb_teensy_handheld.step`.

Coordinate frame (matches KiCad STEP export):
  - X: 0.0 .. 80.0 mm  (left edge .. right edge of PCB)
  - Y: -100.0 .. 0.0 mm (bottom edge .. top edge of PCB; cad_y = -kicad_y)
  - Z: 0.0 = PCB B.Cu (rear), +1.6062 = PCB F.Cu (front)

Design target (Rev 2 — Flat-Back Internal Battery Edition):
  - Process: FDM 3D printing (PLA / PETG, 0.4 mm nozzle, 0.2 mm layers, 100% support-free)
  - Overall size: 88.0 x 108.0 x 27.6 mm (completely flat back, zero battery bump!)
  - Teensy 4.1 on standard 2.54 mm female pin sockets (8.5 mm socket -> ~15.0 mm stack)
  - Internal LiPo bay: tailored to Marutsu 1634091 / DATA POWER DTP673450(PHR)
    (3.7V 1200mAh, 50.3 x 34.5 x 6.9 mm max -> 53.0 x 35.4 x 7.6 mm internal cradle)
  - Internal Speaker bay (rear lower-left): 14.6 x 20.6 mm cradle (fits 20x14 mm rectangular
    or Dia 15 mm round 8-ohm 1W speaker) + diagonal Game Boy acoustic slots
  - Fasteners: 6x M2.5 x 16..18 mm self-tapping directly into Front Shell bosses
  - Buttons: full 3D-printable set (D-Pad w/ anti-crush pivot, A, B, SEL, START, Power Slider)
"""

from pathlib import Path
from build123d import *

# ==============================================================================
# 1. PARAMETRIC DIMENSIONS (all in mm)
# ==============================================================================

# --- PCB Reference (from pcb/design_data.py + KiCad STEP exact Z bounds) ---
PCB_W = 80.0
PCB_H = 100.0
PCB_BOT_Z = 0.0
PCB_TOP_Z = 1.62             # KiCad STEP max_z is 1.6062 mm (FR4 + soldermask)
PCB_CORNER_R = 3.0

# Mounting holes H1..H6 in CAD (x, -kicad_y)
MOUNTING_HOLES = [
    ("H1", 4.5, -4.5),
    ("H2", 75.5, -4.5),
    ("H3", 4.5, -52.0),
    ("H4", 75.5, -21.0),
    ("H5", 4.5, -95.5),
    ("H6", 75.5, -95.5),
]

# LCD (ER-TFT024IPS-3) in CAD coordinates
LCD_OUTLINE_X0, LCD_OUTLINE_X1 = 10.27, 69.73
LCD_OUTLINE_Y0, LCD_OUTLINE_Y1 = -47.72, -5.00
LCD_AA_X0, LCD_AA_X1 = 17.87, 66.83
LCD_AA_Y0, LCD_AA_Y1 = -44.72, -8.00
LCD_THICK = 2.30
LCD_TAPE_THICK = 0.25        # double-sided adhesive tape on F.Cu

# Tactile switches (Alps SKQG 5.2x5.2mm, 1.5mm height on F.Cu)
SW_HEIGHT = 1.50
SW_TOP_Z = PCB_TOP_Z + SW_HEIGHT  # 3.12 mm
SW_POS = {
    "RIGHT": (27.5, -77.5),
    "LEFT":  (12.5, -77.5),
    "UP":    (20.0, -70.5),
    "DOWN":  (20.0, -85.0),
    "A":     (66.5, -72.5),
    "B":     (54.5, -79.0),
    "SEL":   (33.5, -89.5),
    "START": (46.5, -89.5),
}
DPAD_CX, DPAD_CY = 20.0, -77.75

# --- FDM & Clearance Tuning (PLA / PETG, 0.4 mm nozzle) ---
FDM_CLEARANCE = 0.35         # radial clearance for moving buttons & slider
FIT_CLEARANCE = 0.15         # snug shell-to-shell tongue/groove lateral clearance per side
WALL_T = 2.6                 # perimeter wall thickness (leaves >=1.20 mm on both tongue & groove!)
FACE_T = 2.0                 # front & rear main face thickness
BEVEL_OUTER = 1.4            # 45-deg bed-friendly outer chamfer (zero overhang droop!)

# --- Outer Envelope (Flat Back, Zero Battery Bump!) ---
SHELL_X0, SHELL_X1 = -4.0, 84.0      # 88.0 mm wide
SHELL_Y0, SHELL_Y1 = -105.0, 3.0     # 108.0 mm tall (inner bottom Y=-102.4 -> 35.4 mm clear below Teensy!)
SHELL_CX = (SHELL_X0 + SHELL_X1) / 2.0   # 40.0
SHELL_CY = (SHELL_Y0 + SHELL_Y1) / 2.0   # -51.0
SHELL_W = SHELL_X1 - SHELL_X0        # 88.0
SHELL_H = SHELL_Y1 - SHELL_Y0        # 108.0
OUTER_CORNER_R = 7.0

# --- Z Stack-Up (Z = 0.0 is PCB B.Cu / shell parting plane) ---
FRONT_INNER_Z = 5.4          # clears LCD (4.17 mm) & button flanges (4.2..5.2 mm)
FRONT_OUTER_Z = FRONT_INNER_Z + FACE_T   # +7.4 mm
PARTING_Z = 0.0              # PCB B.Cu plane
LIP_H = 1.2                  # interlocking tongue/groove height
LIP_T = 1.35                 # groove width (outer wall = 1.25 mm, rear tongue = 1.20 mm!)

# Rear inner Z = -18.2 mm gives:
#   - Teensy 4.1 (Z=0..-15.0 mm): 3.2 mm rear clearance
#   - DTP673450 LiPo (6.9 mm thick, Z=-18.2..-11.3 mm): 3.3 mm clearance above J_BAT plug (Z=-8.0 mm)!
#   - Total flat-back handheld thickness = 7.4 + 20.2 = 27.6 mm (Game Boy Color = 27.0 mm!)
REAR_INNER_Z = -18.2
REAR_OUTER_Z = REAR_INNER_Z - FACE_T     # -20.2 mm

# --- M2.5 Self-Tapping Bosses ---
M25_PILOT_D = 2.15           # self-tapping pilot bore in Front Shell PLA/PETG
M25_CLEAR_D = 2.80           # through-hole in Rear Shell
M25_CBORE_D = 4.60           # M2.5 SHCS (DIN 912 head 4.5 mm) counterbore diameter
M25_BOSS_OD = 5.60           # Front boss OD (H1..H6)
M25_REAR_SEAT_Z = -12.2      # screw head seat below cart slot -> 6x M2.5 x 16..18 mm screws!

# --- Cartridge Bay (GB / GBC / GBA Top-Loading) ---
CART_CX = 44.0
CART_WELL_W = 57.8           # X = 15.1 .. 72.9 (clears 57.2mm GB/GBC & 57.0mm GBA + >=1.2mm wall at H2/H4!)
CART_WELL_X0 = CART_CX - CART_WELL_W / 2.0  # 15.1
CART_WELL_X1 = CART_CX + CART_WELL_W / 2.0  # 72.9
CART_WELL_Y0 = -43.2         # bottom stop right below J_CART (Y=-43.1)

# --- Internal LiPo Battery Cradle: Marutsu 1634091 / DATA POWER DTP673450(PHR) ---
# Spec: 3.7V 1200mAh, L=50.0..52.0 mm, W=34.0..34.5 mm, T=6.7..6.9 mm
# Horizontal placement below Teensy 4.1 (Y=-67.0..-102.4), clear of H6 (X=75.5) & J_BAT Z=-8.0!
BAT_X0, BAT_X1 = 19.2, 72.2  # 53.0 mm wide (fits 50..52 mm DTP673450 + wire relief toward J_BAT X=68)
BAT_Y0, BAT_Y1 = -102.4, -67.0  # 35.4 mm tall (fits 34.5 mm DTP673450 cleanly below Teensy Y=-66.97!)
BAT_CX = (BAT_X0 + BAT_X1) / 2.0        # 45.7
BAT_CY = (BAT_Y0 + BAT_Y1) / 2.0        # -84.7
BAT_W = BAT_X1 - BAT_X0                 # 53.0
BAT_H = BAT_Y1 - BAT_Y0                 # 35.4
BAT_SPEC_L, BAT_SPEC_W, BAT_SPEC_T = 50.3, 34.5, 6.9

# --- Internal Compact Speaker Cradle (Rear Lower-Left, fits 20x14 mm rectangular or Dia 15 mm round!) ---
# Positioned at X=1.8..16.4 (14.6 mm wide) x Y=-88.5..-67.9 (20.6 mm tall), 3.8 mm clear of H5 (4.5,-95.5)
# and 6.2 mm clear above J_SPK (12.0, -91.0, Z=0..-8.0)!
SPK_CX, SPK_CY = 9.1, -78.2
SPK_POCKET_W = 14.6          # fits 14 mm wide 20x14 box speaker (or Dia 15 mm round with slight trim)
SPK_POCKET_H = 20.6          # fits 20 mm tall 20x14 box speaker
SPK_WALL_T = 1.6
SPK_WALL_H = 4.4             # holds 3.5..4.5 mm thick speaker cleanly

# --- Button Dimensions ---
BTN_AB_D = 10.0
BTN_AB_HOLE_D = BTN_AB_D + 2 * FDM_CLEARANCE    # 10.7 mm
BTN_AB_FLANGE_D = 12.2
BTN_AB_PROTRUSION = 2.4      # proud of FRONT_OUTER_Z -> Z = 9.8 mm

BTN_PILL_W, BTN_PILL_H = 9.0, 4.2
BTN_PILL_HOLE_W = BTN_PILL_W + 2 * FDM_CLEARANCE  # 9.7 mm
BTN_PILL_HOLE_H = BTN_PILL_H + 2 * FDM_CLEARANCE  # 4.9 mm
BTN_PILL_PROTRUSION = 1.6    # proud of FRONT_OUTER_Z -> Z = 9.0 mm

DPAD_SPAN = 22.8
DPAD_ARM_W = 7.4
DPAD_HOLE_SPAN = DPAD_SPAN + 2 * FDM_CLEARANCE    # 23.5 mm
DPAD_HOLE_ARM_W = DPAD_ARM_W + 2 * FDM_CLEARANCE  # 8.1 mm
DPAD_PROTRUSION = 2.4        # proud of FRONT_OUTER_Z -> Z = 9.8 mm

BTN_FLANGE_Z0 = 4.2          # bottom of flange
BTN_FLANGE_Z1 = 5.2          # top of flange (0.2 mm below FRONT_INNER_Z = 5.4)
BTN_ACTUATOR_Z = SW_TOP_Z + 0.12  # 3.24 mm (0.12 mm clearance above 3.12 mm tact top)


# ==============================================================================
# 2. CLEAN ANALYTIC HELPER PRIMITIVES (Zero BSpline lofts -> 100% watertight!)
# ==============================================================================

def rounded_rect_prism(cx: float, cy: float, w: float, h: float, r: float, z0: float, z1: float) -> Solid:
    with BuildPart() as bp:
        with BuildSketch(Plane.XY.offset(z0)):
            with Locations((cx, cy)):
                RectangleRounded(w, h, r)
        extrude(amount=z1 - z0)
    return bp.part


def chamfered_rounded_box(
    cx: float, cy: float, w: float, h: float, r: float, z0: float, z1: float,
    chamfer_z0: float = 0.0, chamfer_z1: float = 0.0,
) -> Solid:
    """Create a 100% analytic watertight rounded box with 45-deg chamfers on z0 and/or z1."""
    with BuildPart() as bp:
        with BuildSketch(Plane.XY.offset(z0)):
            with Locations((cx, cy)):
                RectangleRounded(w, h, r)
        extrude(amount=z1 - z0)
        if chamfer_z0 > 0.0:
            bot_face = bp.faces().sort_by(Axis.Z)[0]
            chamfer(bot_face.edges(), length=chamfer_z0)
        if chamfer_z1 > 0.0:
            top_face = bp.faces().sort_by(Axis.Z)[-1]
            chamfer(top_face.edges(), length=chamfer_z1)
    return bp.part


def stadium_prism(cx: float, cy: float, w: float, h: float, z0: float, z1: float) -> Solid:
    r = min(w, h) / 2.0 - 0.05
    return rounded_rect_prism(cx, cy, w, h, r, z0, z1)


def cross_prism(cx: float, cy: float, span: float, arm_w: float, r: float, z0: float, z1: float) -> Solid:
    with BuildPart() as bp:
        with BuildSketch(Plane.XY.offset(z0)):
            with Locations((cx, cy)):
                RectangleRounded(span, arm_w, r)
                RectangleRounded(arm_w, span, r)
        extrude(amount=z1 - z0)
    return bp.part


# ==============================================================================
# 3. FRONT SHELL (Prints 100% flat face-down on Z = +7.4 mm!)
# ==============================================================================

def build_front_shell() -> Solid:
    shell = chamfered_rounded_box(
        SHELL_CX, SHELL_CY, SHELL_W, SHELL_H, OUTER_CORNER_R,
        PARTING_Z, FRONT_OUTER_Z, chamfer_z1=BEVEL_OUTER,
    )

    in_w = SHELL_W - 2 * WALL_T
    in_h = SHELL_H - 2 * WALL_T
    in_r = max(1.5, OUTER_CORNER_R - WALL_T)
    cavity = rounded_rect_prism(SHELL_CX, SHELL_CY, in_w, in_h, in_r, PARTING_Z - 1.0, FRONT_INNER_Z)
    shell = shell - cavity

    # Perimeter mating groove (stepped lip at parting line Z = 0.0..+1.2 mm)
    lip_in_w = SHELL_W - 2 * (WALL_T - LIP_T)
    lip_in_h = SHELL_H - 2 * (WALL_T - LIP_T)
    lip_in_r = max(1.5, OUTER_CORNER_R - (WALL_T - LIP_T))
    groove = rounded_rect_prism(SHELL_CX, SHELL_CY, lip_in_w, lip_in_h, lip_in_r, PARTING_Z - 0.5, PARTING_Z + LIP_H)
    shell = shell - groove

    # Left-edge FPC fold relief channel (X = -2.5..0.0, Y = -45.0..-13.0, Z = 0.0..+4.2)
    fpc_relief = Pos(-1.25, -29.0, 2.1) * Box(2.8, 33.0, 4.4)
    shell = shell - fpc_relief

    # 1) 6x M2.5 self-tapping PCB bosses (Z = PCB_TOP_Z=1.62 .. FRONT_INNER_Z+0.5)
    for name, hx, hy in MOUNTING_HOLES:
        boss = Pos(hx, hy, (PCB_TOP_Z + FRONT_INNER_Z + 0.5) / 2.0) * Cylinder(
            radius=M25_BOSS_OD / 2.0,
            height=(FRONT_INNER_Z + 0.5 - PCB_TOP_Z),
        )
        shell = shell + boss

    # 2) LCD alignment cradle walls (Top, Bottom, Right; Left stays OPEN for 50-pin FPC exit!)
    lcd_c_x0 = LCD_OUTLINE_X0 - 0.35
    lcd_c_x1 = LCD_OUTLINE_X1 + 0.35
    lcd_c_y0 = LCD_OUTLINE_Y0 - 0.35
    lcd_c_y1 = LCD_OUTLINE_Y1 + 0.35
    cradle_t = 1.4
    cradle_z0, cradle_z1 = 3.0, FRONT_INNER_Z + 0.4
    cradle_h = cradle_z1 - cradle_z0
    cradle_zc = (cradle_z0 + cradle_z1) / 2.0

    rib_top = Pos((lcd_c_x0 + lcd_c_x1) / 2.0, lcd_c_y1 + cradle_t / 2.0, cradle_zc) * Box(
        (lcd_c_x1 - lcd_c_x0) + cradle_t, cradle_t, cradle_h
    )
    rib_bot = Pos((lcd_c_x0 + lcd_c_x1) / 2.0, lcd_c_y0 - cradle_t / 2.0, cradle_zc) * Box(
        (lcd_c_x1 - lcd_c_x0) + cradle_t, cradle_t, cradle_h
    )
    rib_rt = Pos(lcd_c_x1 + cradle_t / 2.0, (lcd_c_y0 + lcd_c_y1) / 2.0, cradle_zc) * Box(
        cradle_t, (lcd_c_y1 - lcd_c_y0) + 2 * cradle_t, cradle_h
    )
    lcd_pad = Pos(
        (LCD_OUTLINE_X0 + LCD_OUTLINE_X1) / 2.0,
        (LCD_OUTLINE_Y0 + LCD_OUTLINE_Y1) / 2.0,
        (4.35 + FRONT_INNER_Z + 0.3) / 2.0,
    ) * Box(
        LCD_OUTLINE_X1 - LCD_OUTLINE_X0,
        LCD_OUTLINE_Y1 - LCD_OUTLINE_Y0,
        FRONT_INNER_Z + 0.3 - 4.35,
    )
    shell = shell + rib_top + rib_bot + rib_rt + lcd_pad

    # 3) PCB perimeter locating ribs (clear of FPC, USB-C, and Teensy USB)
    shelf_z0, shelf_z1 = PCB_TOP_Z, FRONT_INNER_Z + 0.2
    shelf_h = shelf_z1 - shelf_z0
    shelf_zc = (shelf_z0 + shelf_z1) / 2.0
    shelf_top = Pos(40.0, 1.15, shelf_zc) * Box(24.0, 1.6, shelf_h)
    shelf_bl = Pos(21.0, -101.4, shelf_zc) * Box(12.0, 2.4, shelf_h)
    shelf_br = Pos(62.0, -101.4, shelf_zc) * Box(12.0, 2.4, shelf_h)
    shelf_rt_top = Pos(81.05, -36.0, shelf_zc) * Box(1.4, 14.0, shelf_h)
    shelf_rt_bot = Pos(81.05, -78.0, shelf_zc) * Box(1.4, 14.0, shelf_h)
    shell = shell + shelf_top + shelf_bl + shelf_br + shelf_rt_top + shelf_rt_bot

    # --- Cut Front Face Openings ---
    # 1) LCD Active Area viewing window + 45-deg stepped front bezel
    lcd_aa_cx = (LCD_AA_X0 + LCD_AA_X1) / 2.0
    lcd_aa_cy = (LCD_AA_Y0 + LCD_AA_Y1) / 2.0
    win_w = (LCD_AA_X1 - LCD_AA_X0) + 1.2   # 50.16 mm
    win_h = (LCD_AA_Y1 - LCD_AA_Y0) + 1.2   # 37.92 mm
    lcd_win = rounded_rect_prism(lcd_aa_cx, lcd_aa_cy, win_w, win_h, 1.2, 3.0, FRONT_OUTER_Z + 1.0)
    lcd_bezel = chamfered_rounded_box(
        lcd_aa_cx, lcd_aa_cy, win_w + 1.6, win_h + 1.6, 2.0,
        FRONT_OUTER_Z - 0.8, FRONT_OUTER_Z + 0.6, chamfer_z0=0.8,
    )
    shell = shell - lcd_win - lcd_bezel

    # Subtle recessed retro screen lens border (0.35 mm deep decorative frame)
    frame_cut = rounded_rect_prism(40.0, -26.36, 62.0, 44.5, 3.0, FRONT_OUTER_Z - 0.35, FRONT_OUTER_Z + 0.5)
    frame_island = rounded_rect_prism(40.0, -26.36, 60.4, 42.9, 2.4, FRONT_OUTER_Z - 0.45, FRONT_OUTER_Z + 0.6)
    shell = shell - (frame_cut - frame_island)

    # 2) D-Pad cross cutout
    dpad_cut = cross_prism(DPAD_CX, DPAD_CY, DPAD_HOLE_SPAN, DPAD_HOLE_ARM_W, 1.5, 4.0, FRONT_OUTER_Z + 1.0)
    shell = shell - dpad_cut

    # 3) A & B circular cutouts
    for key in ("A", "B"):
        bx, by = SW_POS[key]
        cut = Pos(bx, by, FRONT_OUTER_Z) * Cylinder(radius=BTN_AB_HOLE_D / 2.0, height=8.0)
        shell = shell - cut

    # 4) SELECT & START stadium cutouts
    for key in ("SEL", "START"):
        bx, by = SW_POS[key]
        cut = stadium_prism(bx, by, BTN_PILL_HOLE_W, BTN_PILL_HOLE_H, 4.0, FRONT_OUTER_Z + 1.0)
        shell = shell - cut

    # 5) 6x M2.5 self-tapping pilot bores (Z = 1.62 .. 6.0 mm, leaving 1.4 mm solid front wall!)
    for name, hx, hy in MOUNTING_HOLES:
        bore = Pos(hx, hy, (PCB_TOP_Z - 0.5 + 6.0) / 2.0) * Cylinder(
            radius=M25_PILOT_D / 2.0,
            height=(6.0 - (PCB_TOP_Z - 0.5)),
        )
        shell = shell - bore

    # 6) Bottom USB-C upper notch (generous 13.6 mm wide pocket for plug overmold)
    usbc_notch = Pos(40.0, SHELL_Y0 + WALL_T / 2.0, 0.8) * Box(13.6, WALL_T + 3.0, 1.8)
    shell = shell - usbc_notch

    assert len(shell.solids()) == 1, f"front_shell split into {len(shell.solids())} solids"
    return shell.solids()[0]


# ==============================================================================
# 4. REAR SHELL — 100% FLAT BACK (Prints flat on Z = -20.2 mm, ZERO supports!)
# ==============================================================================

def build_rear_shell() -> Solid:
    shell = chamfered_rounded_box(
        SHELL_CX, SHELL_CY, SHELL_W, SHELL_H, OUTER_CORNER_R,
        REAR_OUTER_Z, PARTING_Z, chamfer_z0=BEVEL_OUTER,
    )

    # Interlocking perimeter tongue rising +1.0 mm into Front Shell groove
    tongue_outer = rounded_rect_prism(
        SHELL_CX, SHELL_CY,
        SHELL_W - 2 * (WALL_T - LIP_T + FIT_CLEARANCE),
        SHELL_H - 2 * (WALL_T - LIP_T + FIT_CLEARANCE),
        max(1.5, OUTER_CORNER_R - (WALL_T - LIP_T + FIT_CLEARANCE)),
        PARTING_Z - 0.5, PARTING_Z + LIP_H - 0.2,
    )
    shell = shell + tongue_outer

    # Hollow interior from Z = REAR_INNER_Z (-18.2) up through parting line
    in_w = SHELL_W - 2 * WALL_T
    in_h = SHELL_H - 2 * WALL_T
    in_r = max(1.5, OUTER_CORNER_R - WALL_T)
    cavity = rounded_rect_prism(SHELL_CX, SHELL_CY, in_w, in_h, in_r, REAR_INNER_Z, PARTING_Z + LIP_H + 1.0)
    shell = shell - cavity

    # --- Internal Structural Features ---
    # 1) Cartridge Pocket Perimeter Frame (U-shaped guide housing on upper back)
    cart_frame_z0 = REAR_OUTER_Z + 0.5
    cart_frame_z1 = -0.5  # stops 0.5 mm below PCB B.Cu
    cart_frame_h = cart_frame_z1 - cart_frame_z0
    cart_frame_zc = (cart_frame_z0 + cart_frame_z1) / 2.0

    cart_wall_l = Pos(CART_WELL_X0 - 1.0, (CART_WELL_Y0 - 1.6 + SHELL_Y1 - 0.5) / 2.0, cart_frame_zc) * Box(
        2.0, (SHELL_Y1 - 0.5) - (CART_WELL_Y0 - 1.6), cart_frame_h
    )
    # Right guide rail merges below C6 capacitor (Z = -19.7..-10.5) so C6 at X=75.5, Y=-13 has full clearance!
    cart_wall_r = Pos(CART_WELL_X1 + 1.2, (CART_WELL_Y0 - 1.6 + SHELL_Y1 - 0.5) / 2.0, (cart_frame_z0 + (-10.5)) / 2.0) * Box(
        2.4, (SHELL_Y1 - 0.5) - (CART_WELL_Y0 - 1.6), (-10.5) - cart_frame_z0
    )
    cart_wall_bot = Pos(CART_CX, CART_WELL_Y0 - 0.8, cart_frame_zc) * Box(
        CART_WELL_W + 4.0, 1.6, cart_frame_h
    )
    shell = shell + cart_wall_l + cart_wall_r + cart_wall_bot

    # 2) 6x Rear M2.5 Standoff Bosses (rising from REAR_OUTER_Z+0.5 up to Z = -0.02)
    #    OD = 7.2 mm on H1/H3/H5/H6 gives 1.30 mm wall around Dia 4.6 mm counterbore (>=1.20 mm FDM!)
    for name, hx, hy in MOUNTING_HOLES:
        b_od = 5.2 if name in ("H2", "H4") else 7.2
        boss = Pos(hx, hy, (REAR_OUTER_Z + 0.5 + (-0.02)) / 2.0) * Cylinder(
            radius=b_od / 2.0, height=((-0.02) - (REAR_OUTER_Z + 0.5))
        )
        shell = shell + boss
        if name in ("H2", "H4"):
            base_boss = Pos(hx, hy, (REAR_OUTER_Z + 0.5 + (-11.5)) / 2.0) * Cylinder(
                radius=3.6, height=((-11.5) - (REAR_OUTER_Z + 0.5))
            )
            shell = shell + base_boss

    # 3) Internal Battery Cradle for Marutsu 1634091 / DTP673450(PHR) (50.3 x 34.5 x 6.9 mm)
    #    Cradle interior: X = 19.2..72.2 (53.0 mm), Y = -102.4..-67.0 (35.4 mm), Z = -18.2..-11.3
    #    - Left divider wall (X = 17.6..19.2, height 6.4 mm): cleanly separates LiPo from Speaker!
    bat_wall_l = Pos(BAT_X0 - 0.8, BAT_CY, REAR_INNER_Z + 3.2) * Box(1.6, BAT_H - 1.0, 6.4)
    #    - Top retaining lip (Y = -67.0..-65.4, height 2.4 mm -> Z = -18.2..-15.8, clears Teensy at Z=-15.0!)
    bat_wall_t = Pos(BAT_CX, BAT_Y1 + 0.8, REAR_INNER_Z + 1.2) * Box(BAT_W + 1.6, 1.6, 2.4)
    #    - Right retaining wall (X = 72.2..73.8, upper half Y = -84..-67, leaving lower-right open for J_BAT wire & H6!)
    bat_wall_r = Pos(BAT_X1 + 0.8, -75.5, REAR_INNER_Z + 3.2) * Box(1.6, 17.0, 6.4)
    shell = shell + bat_wall_l + bat_wall_t + bat_wall_r

    # 4) Internal Compact Speaker Cradle (fits 20x14 mm rectangular or Dia 15 mm round 8-ohm 1W speaker!)
    #    Interior: X = 1.8..16.4 (14.6 mm), Y = -88.5..-67.9 (20.6 mm), Z = -18.2..-13.8
    spk_outer = Pos(SPK_CX, SPK_CY, REAR_INNER_Z + SPK_WALL_H / 2.0) * Box(
        SPK_POCKET_W + 2 * SPK_WALL_T, SPK_POCKET_H + 2 * SPK_WALL_T, SPK_WALL_H
    )
    spk_inner = Pos(SPK_CX, SPK_CY, REAR_INNER_Z + SPK_WALL_H / 2.0 + 0.2) * Box(
        SPK_POCKET_W, SPK_POCKET_H, SPK_WALL_H + 1.0
    )
    # Wire exit notch on bottom of speaker cradle pointing toward J_SPK (12.0, -91.0)
    spk_notch = Pos(11.5, SPK_CY - SPK_POCKET_H / 2.0 - SPK_WALL_T / 2.0, REAR_INNER_Z + SPK_WALL_H / 2.0 + 0.5) * Box(
        5.0, SPK_WALL_T + 2.0, SPK_WALL_H + 2.0
    )
    shell = shell + (spk_outer - spk_inner - spk_notch)

    # --- Cut Rear Openings, Cartridge Well, Speaker Grille & Side Ports ---
    # 1) Top-Loading Cartridge Well: open from top Y=+3.0 down to Y=CART_WELL_Y0 (-43.2)
    cart_slot_inner = Pos(CART_CX, (CART_WELL_Y0 + SHELL_Y1 + 2.0) / 2.0, (-11.0 + PARTING_Z + 2.0) / 2.0) * Box(
        CART_WELL_W, SHELL_Y1 + 2.0 - CART_WELL_Y0, (PARTING_Z + 2.0) - (-11.0)
    )
    # Generous rear thumb-grip window (since back is flat, opens cleanly down to Y = -40.0!)
    cart_rear_win = rounded_rect_prism(
        CART_CX, (-40.0 + SHELL_Y1 + 4.0) / 2.0,
        48.0, (SHELL_Y1 + 4.0) - (-40.0),
        4.0, REAR_OUTER_Z - 1.0, PARTING_Z + 2.0,
    )
    cart_top_mouth = Pos(CART_CX, SHELL_Y1 - 1.5, (-11.0 + PARTING_Z + 2.0) / 2.0) * Box(
        CART_WELL_W, 8.0, (PARTING_Z + 2.0) - (-11.0)
    )
    shell = shell - cart_slot_inner - cart_rear_win - cart_top_mouth

    # 2) 6x M2.5 Through-Holes + Rear Counterbores (all 6 seats at Z = -12.2 mm -> 6x M2.5 x 16..18 mm!)
    for name, hx, hy in MOUNTING_HOLES:
        thru = Pos(hx, hy, (REAR_OUTER_Z - 1.0 + PARTING_Z + 1.0) / 2.0) * Cylinder(
            radius=M25_CLEAR_D / 2.0, height=(PARTING_Z - REAR_OUTER_Z + 2.0)
        )
        cbore = Pos(hx, hy, (REAR_OUTER_Z - 1.0 + M25_REAR_SEAT_Z) / 2.0) * Cylinder(
            radius=M25_CBORE_D / 2.0, height=(M25_REAR_SEAT_Z - (REAR_OUTER_Z - 1.0))
        )
        shell = shell - thru - cbore

    # 3) Classic Diagonal Speaker Grille over the 20x14 mm speaker pocket (4 slots rotated 35 deg)
    with BuildPart() as bp_grille:
        with BuildSketch(Plane.XY.offset(REAR_OUTER_Z - 1.0)):
            with Locations((SPK_CX, SPK_CY)):
                for i, length in [(-1.5, 9.0), (-0.5, 12.5), (0.5, 12.5), (1.5, 9.0)]:
                    with Locations(Rot(0, 0, 35) * Pos(0, i * 3.6)):
                        RectangleRounded(length, 1.7, 0.8)
        extrude(amount=FACE_T + 2.0)
    shell = shell - bp_grille.part

    # 4) Teensy 4.1 Program Button Access Hole (X=29.0, Y=-58.0, directly behind Teensy!)
    prog_hole = stadium_prism(29.0, -58.0, 5.5, 3.2, REAR_OUTER_Z - 1.0, REAR_INNER_Z + 1.0)
    shell = shell - prog_hole

    # 5) Left Wall: Power Slide Switch Cutout (opens cleanly to parting line Z=+1.5 -> zero thin 0.1mm bridge!)
    pwr_slot = Pos(SHELL_X0 + WALL_T / 2.0, -62.5, (-4.3 + 1.5) / 2.0) * Box(WALL_T + 4.0, 11.4, 5.8)
    shell = shell - pwr_slot

    # 6) Left Wall: Clean Full-Width FPC Tongue Cutout (removes tongue completely at Y=-45.5..-12.5 -> zero thin sliver!)
    fpc_tongue_cut = Pos(-1.8, -29.0, 0.5) * Box(2.4, 33.0, 2.0)
    shell = shell - fpc_tongue_cut

    # 7) Right Wall: Teensy 4.1 Micro-USB Cutout (Y=-58.0, Z=-15.5..-8.5)
    teensy_usb_cut = Pos(SHELL_X1 - WALL_T / 2.0, -58.0, -12.0) * Box(WALL_T + 4.0, 12.5, 7.2)
    shell = shell - teensy_usb_cut

    # 8) Bottom Wall: USB-C Charging Port Cutout (generous 13.6 x 7.2 mm opening for plug overmold)
    usbc_cut = Pos(40.0, SHELL_Y0 + WALL_T / 2.0, -2.6) * Box(13.6, WALL_T + 4.0, 5.6)
    shell = shell - usbc_cut

    # 9) Bottom Wall: Charging LED Viewing Holes (LED1 RED at X=52.0, LED2 GRN at X=57.5, Z=-1.4)
    for lx in (52.0, 57.5):
        led_hole = Pos(lx, SHELL_Y0 + WALL_T / 2.0, -1.4) * Rot(90, 0, 0) * Cylinder(
            radius=1.2, height=WALL_T + 4.0
        )
        shell = shell - led_hole

    assert len(shell.solids()) == 1, f"rear_shell split into {len(shell.solids())} solids"
    return shell.solids()[0]


# ==============================================================================
# 5. 3D-PRINTABLE BUTTON SET (100% Support-Free FDM Geometry!)
# ==============================================================================

def build_dpad() -> Solid:
    """Support-free face-down printable D-Pad with 45-deg self-supporting collar & anti-crush pivot."""
    top_z = FRONT_OUTER_Z + DPAD_PROTRUSION  # 9.8 mm (sits flat on bed when flipped!)

    # Cross cap protruding through front shell
    cap = cross_prism(DPAD_CX, DPAD_CY, DPAD_SPAN, DPAD_ARM_W, 1.2, BTN_FLANGE_Z0 - 0.3, top_z)

    # 45-deg self-supporting flared anti-fallout cross collar (prints face-down with ZERO overhang > 45 deg!)
    # Z = 3.9 .. 5.3 mm (1.4 mm tall), chamfered 1.05 mm at 45 deg -> leaves crisp 0.35 mm vertical rim, 100% watertight!
    with BuildPart() as bp_collar:
        with BuildSketch(Plane.XY.offset(BTN_FLANGE_Z0 - 0.3)):  # Z = 3.9 mm
            with Locations((DPAD_CX, DPAD_CY)):
                RectangleRounded(DPAD_SPAN + 2.4, DPAD_ARM_W + 2.4, 1.8)
                RectangleRounded(DPAD_ARM_W + 2.4, DPAD_SPAN + 2.4, 1.8)
        extrude(amount=1.4)  # Z = 3.9 .. 5.3 mm
        top_f = bp_collar.faces().sort_by(Axis.Z)[-1]
        chamfer(top_f.edges(), length=1.05)
    collar = bp_collar.part

    # 4 actuator nubs aligned to SW1..SW4 centers, bottom at BTN_ACTUATOR_Z (3.24 mm)
    nubs = None
    for key in ("UP", "DOWN", "LEFT", "RIGHT"):
        sx, sy = SW_POS[key]
        nub = Pos(sx, sy, (BTN_ACTUATOR_Z + BTN_FLANGE_Z0 + 0.2) / 2.0) * Cylinder(
            radius=2.1, height=(BTN_FLANGE_Z0 + 0.2 - BTN_ACTUATOR_Z)
        )
        nubs = nub if nubs is None else (nubs + nub)

    # Central anti-crush rocker pivot post + 45-deg tapered tip (bottom at Z = 1.97 mm, 100% watertight!)
    pivot_stem = Pos(DPAD_CX, DPAD_CY, (2.77 + BTN_FLANGE_Z0 + 0.2) / 2.0) * Cylinder(
        radius=1.35, height=(BTN_FLANGE_Z0 + 0.2 - 2.77)
    )
    pivot_tip = Pos(DPAD_CX, DPAD_CY, (1.97 + 2.77) / 2.0) * Cone(
        bottom_radius=0.55, top_radius=1.35, height=0.80
    )
    dpad = cap + collar + nubs + pivot_stem + pivot_tip
    assert len(dpad.solids()) == 1
    return dpad.solids()[0]


def build_round_button(cx: float, cy: float) -> Solid:
    """Support-free upright printable A/B button (flat bottom at Z=3.24 mm rests flat on bed!)."""
    top_z = FRONT_OUTER_Z + BTN_AB_PROTRUSION  # 9.8 mm
    with BuildPart() as bp:
        with BuildSketch(Plane.XY.offset(BTN_ACTUATOR_Z)):
            with Locations((cx, cy)):
                Circle(BTN_AB_D / 2.0)
        extrude(amount=top_z - BTN_ACTUATOR_Z)
        top_face = bp.faces().sort_by(Axis.Z)[-1]
        chamfer(top_face.edges(), length=0.7)
    cap = bp.part

    # Full-base anti-fallout flange flush with bottom actuator face Z=3.24..5.20 mm -> ZERO overhang upright!
    flange = Pos(cx, cy, (BTN_ACTUATOR_Z + BTN_FLANGE_Z1) / 2.0) * Cylinder(
        radius=BTN_AB_FLANGE_D / 2.0, height=(BTN_FLANGE_Z1 - BTN_ACTUATOR_Z)
    )
    btn = cap + flange
    assert len(btn.solids()) == 1
    return btn.solids()[0]


def build_pill_button(cx: float, cy: float) -> Solid:
    """Support-free upright printable SEL/START pill button (flat bottom at Z=3.24 mm rests flat on bed!)."""
    top_z = FRONT_OUTER_Z + BTN_PILL_PROTRUSION  # 9.0 mm
    cap = chamfered_rounded_box(
        cx, cy, BTN_PILL_W, BTN_PILL_H, min(BTN_PILL_W, BTN_PILL_H) / 2.0 - 0.05,
        BTN_ACTUATOR_Z, top_z, chamfer_z1=0.45,
    )
    # Full-base anti-fallout flange flush with bottom actuator face Z=3.24..5.20 mm -> ZERO overhang upright!
    flange = stadium_prism(cx, cy, BTN_PILL_W + 2.0, BTN_PILL_H + 2.0, BTN_ACTUATOR_Z, BTN_FLANGE_Z1)
    btn = cap + flange
    assert len(btn.solids()) == 1
    return btn.solids()[0]


def build_power_slider() -> Solid:
    """Support-free flat-lying thumb slider cap fitting over C&K PCM12SMTR left-edge actuator."""
    # Uniform Z span (-3.85 .. -0.55) so entire slider lies 100% flat on bed with ZERO overhangs!
    # Retained inside the 11.4 mm Y-slot by the 13.5 mm tall inner flange.
    z0, z1 = -3.85, -0.55
    zc, zh = (z0 + z1) / 2.0, z1 - z0  # height 3.30 mm inside 4.2+ mm slot
    flange = Pos(-0.55, -62.5, zc) * Box(1.1, 13.5, zh)
    neck = Pos(-2.60, -62.5, zc) * Box(3.3, 5.2, zh)
    nub = rounded_rect_prism(-4.8, -62.5, 1.8, 6.2, 0.7, z0, z1)
    slider = flange + neck + nub
    # Through-notch pocket on +X face to grip PCM12SMTR actuator cleanly (prints flat with zero bridge!)
    pocket = Pos(-0.2, -62.5, zc) * Box(1.6, 1.9, zh + 1.0)
    slider = slider - pocket
    assert len(slider.solids()) == 1
    return slider.solids()[0]


# ==============================================================================
# 6. REFERENCE MODELS (PCB + Marutsu DTP673450 Battery + 20x14 Speaker)
# ==============================================================================

def build_pcb_reference() -> Solid:
    step_path = Path(r"\\wsl.localhost\Ubuntu\home\nakamo\workspace\gb_emu\pcb\gb_teensy_handheld\production\gb_teensy_handheld.step")
    if step_path.exists():
        try:
            imported = import_step(str(step_path))
            solids = imported.solids()
            if solids:
                return solids[0]
        except Exception:
            pass
    pcb = rounded_rect_prism(PCB_W / 2.0, -PCB_H / 2.0, PCB_W, PCB_H, PCB_CORNER_R, 0.0, 1.6)
    for _, hx, hy in MOUNTING_HOLES:
        pcb = pcb - (Pos(hx, hy, 0.8) * Cylinder(radius=1.35, height=2.6))
    return pcb


def build_battery_reference() -> Solid:
    """Reference mockup of Marutsu 1634091 / DATA POWER DTP673450(PHR) (50.3 x 34.5 x 6.9 mm)."""
    z0 = REAR_INNER_Z + 0.15  # resting on thin double-sided tape on rear inner floor
    return rounded_rect_prism(BAT_CX - 0.5, BAT_CY, BAT_SPEC_L, BAT_SPEC_W, 1.5, z0, z0 + BAT_SPEC_T)


def build_speaker_reference() -> Solid:
    """Reference mockup of compact 20 x 14 x 4.0 mm 8-ohm 1W box speaker."""
    z0 = REAR_INNER_Z + 0.15
    return rounded_rect_prism(SPK_CX, SPK_CY, 14.0, 20.0, 1.2, z0, z0 + 4.0)


# ==============================================================================
# 7. ASSEMBLY & EXPORT
# ==============================================================================

front_shell = build_front_shell()
front_shell.label = "front_shell"
front_shell.color = Color(0.86, 0.87, 0.84)  # Retro Game Boy warm light grey

rear_shell = build_rear_shell()
rear_shell.label = "rear_shell"
rear_shell.color = Color(0.78, 0.80, 0.77)

btn_dpad = build_dpad()
btn_dpad.label = "btn_dpad"
btn_dpad.color = Color(0.16, 0.17, 0.19)  # Charcoal dark grey

btn_a = build_round_button(*SW_POS["A"])
btn_a.label = "btn_a"
btn_a.color = Color(0.58, 0.12, 0.28)     # Classic DMG magenta/berry

btn_b = build_round_button(*SW_POS["B"])
btn_b.label = "btn_b"
btn_b.color = Color(0.58, 0.12, 0.28)

btn_sel = build_pill_button(*SW_POS["SEL"])
btn_sel.label = "btn_sel"
btn_sel.color = Color(0.32, 0.34, 0.37)

btn_start = build_pill_button(*SW_POS["START"])
btn_start.label = "btn_start"
btn_start.color = Color(0.32, 0.34, 0.37)

btn_pwr = build_power_slider()
btn_pwr.label = "btn_pwr_slider"
btn_pwr.color = Color(0.16, 0.17, 0.19)

pcb_ref = build_pcb_reference()
pcb_ref.label = "pcb_reference"
pcb_ref.color = Color(0.10, 0.42, 0.22)   # PCB green

bat_ref = build_battery_reference()
bat_ref.label = "lipo_dtp673450_ref"
bat_ref.color = Color(0.82, 0.84, 0.88)   # Silver LiPo pouch

spk_ref = build_speaker_reference()
spk_ref.label = "speaker_20x14_ref"
spk_ref.color = Color(0.15, 0.15, 0.18)   # Black box speaker

OUT_DIR = Path(r"\\wsl.localhost\Ubuntu\home\nakamo\workspace\gb_emu\shell\output")
OUT_DIR.mkdir(parents=True, exist_ok=True)


def _place_on_bed(part: Solid, flip_x180: bool = False) -> Solid:
    p = Rot(180, 0, 0) * part if flip_x180 else part
    bb = p.bounding_box()
    return Pos(-(bb.min.X + bb.max.X) / 2.0, -(bb.min.Y + bb.max.Y) / 2.0, -bb.min.Z) * p


# Print-bed-oriented STLs (Z = 0 on build plate, 100% support-free!)
export_stl(_place_on_bed(front_shell, flip_x180=True), str(OUT_DIR / "01_front_shell.stl"))
export_stl(_place_on_bed(rear_shell, flip_x180=False), str(OUT_DIR / "02_rear_shell.stl"))

# Buttons laid flat on bed (D-pad face-down w/ 45-deg collar, A/B/SEL/START upright w/ flat base, slider flat!)
b_dpad_bed = _place_on_bed(btn_dpad, flip_x180=True)
b_a_bed = Pos(26, 0, 0) * _place_on_bed(btn_a, flip_x180=False)
b_b_bed = Pos(42, 0, 0) * _place_on_bed(btn_b, flip_x180=False)
b_sel_bed = Pos(26, -16, 0) * _place_on_bed(btn_sel, flip_x180=False)
b_start_bed = Pos(42, -16, 0) * _place_on_bed(btn_start, flip_x180=False)
b_pwr_bed = Pos(0, -22, 0) * _place_on_bed(btn_pwr, flip_x180=False)

buttons_plate = Compound(children=[b_dpad_bed, b_a_bed, b_b_bed, b_sel_bed, b_start_bed, b_pwr_bed])
export_stl(buttons_plate, str(OUT_DIR / "03_buttons_plate.stl"))

# Verify every exported STL is watertight & manifold via trimesh!
import trimesh
for stl_name in ("01_front_shell.stl", "02_rear_shell.stl", "03_buttons_plate.stl"):
    m = trimesh.load(str(OUT_DIR / stl_name), force="mesh")
    parts_wt = [c.is_watertight for c in m.split(only_watertight=False)]
    print(f"[STL CHECK] {stl_name}: watertight={m.is_watertight}, parts_wt={parts_wt}, faces={len(m.faces)}, extents={[round(v, 2) for v in m.extents]}")
    assert m.is_watertight, f"{stl_name} is NOT watertight! parts_wt={parts_wt}"

# Remove obsolete battery cover files from rev 1 if present
for old_name in ("03_battery_cover.stl", "03_battery_cover.step", "04_buttons_plate.stl"):
    old_p = OUT_DIR / old_name
    if old_p.exists():
        old_p.unlink()

# Export individual STEPs for per-part FDM DFM audit
export_step(front_shell, str(OUT_DIR / "01_front_shell.step"))
export_step(rear_shell, str(OUT_DIR / "02_rear_shell.step"))

# Shell-only multi-body STEP (printable parts only)
shell_only_asm = Compound(
    label="gb_teensy_shell_only",
    children=[front_shell, rear_shell, btn_dpad, btn_a, btn_b, btn_sel, btn_start, btn_pwr],
)
export_step(shell_only_asm, str(OUT_DIR / "gb_teensy_shell_only.step"))

# Full assembly with PCB + Marutsu DTP673450 LiPo + 20x14 Speaker references!
result = Compound(
    label="gb_teensy_handheld_assembly",
    children=[
        front_shell, rear_shell,
        btn_dpad, btn_a, btn_b, btn_sel, btn_start, btn_pwr,
        pcb_ref, bat_ref, spk_ref,
    ],
)
export_step(result, str(OUT_DIR / "gb_teensy_handheld_assembly.step"))
