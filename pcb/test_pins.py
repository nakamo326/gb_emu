"""ファームウェア・基板データ・配線文書の間で、ピン割り当てが食い違っていないことを確かめる。

    python3 -m unittest discover -s pcb

ずれたまま発注・配線すると実物を作り直すことになるので、`main.rs` を正として突き合わせる。
"""

import re
import unittest
from pathlib import Path

import design_data

ROOT = Path(__file__).resolve().parents[1]
MAIN_RS = (ROOT / "teensy/src/main.rs").read_text()
INPUT_RS = (ROOT / "teensy/src/input.rs").read_text()

# Teensy 4.1 のヘッダ位置 (左列 L1-L24、右列 R1-R24) にある GPIO 番号。電源・GND の位置は含めない。
HEADER = (
    {f"L{i + 2}": i for i in range(13)}
    | {f"L{i - 8}": i for i in range(24, 33)}
    | {f"R{27 - i}": i for i in range(13, 24)}
    | {f"R{57 - i}": i for i in range(33, 42)}
)

COMPONENTS = {c.ref: c for c in design_data.build_components()}


def firmware_pins():
    """信号名 (基板のネット名) → Teensy ピン番号。"""

    def find(pattern):
        return [int(n) for n in re.search(pattern, MAIN_RS, re.S).groups()]

    pins = {}
    # A15 だけは SAI2_MCLK と共用するため `P33::new()` で作り直している
    cart = re.search(r"cartridge::CartPins \{(.*?)\n        \},", MAIN_RS, re.S)[1]
    for name, pin in re.findall(r"^\s+(\w+): .*?\b[pP](\d+)\b", cart, re.M):
        pins["T_" + (f"n{name[2:].upper()}" if name.startswith("n_") else name.upper())] = int(pin)
    pins |= zip(["I2S_DATA", "I2S_BCLK", "I2S_LRCLK"], find(r"SaiAudio::new\(.*?pins\.p(\d+), pins\.p\d+, pins\.p(\d+), pins\.p(\d+)\)"))
    pins |= zip(
        ["BTN_SEL_DIR", "BTN_SEL_ACT", "BTN_IN0", "BTN_IN1", "BTN_IN2", "BTN_IN3"],
        find(r"GpioInput::new\(" + r".*?pins\.p(\d+)" * 6),
    )
    pins["LCD_MOSI"], pins["LCD_SCK"] = find(r"spi_sdo = pins\.p(\d+);.*?spi_sck = pins\.p(\d+);")
    (pins["LCD_DC"],) = find(r"let dc = gpio2\.output\(pins\.p(\d+)\)")
    (pins["BL_PWM"],) = find(r"Output::new_a\(pins\.p(\d+)\)")
    (pins["VBAT_ADC"],) = find(r"AnalogInput::new\(pins\.p(\d+)\)")
    return pins


FIRMWARE = firmware_pins()


def table_rows(path, columns):
    """Markdown の表のうち、列数が一致する行をセルのリストで返す。"""
    for line in (ROOT / "docs" / path).read_text().splitlines():
        cells = [c.strip() for c in line.strip("|").split("|")] if line.startswith("|") else []
        if len(cells) == columns:
            yield cells


class PinAssignment(unittest.TestCase):
    def test_all_42_pins_are_assigned_once(self):
        self.assertEqual(sorted(FIRMWARE.values()), list(range(42)))

    def test_board_matches_firmware(self):
        board = {}
        for number, net in COMPONENTS["U_MCU"].pins.items():
            n = int(number)
            position = f"L{n}" if n <= 24 else f"R{n - 24}"
            if position in HEADER:
                board[net] = HEADER[position]
        self.assertEqual(board, FIRMWARE)

    def test_gpio_table_matches_firmware(self):
        documented = {}
        for pin, position, normal, real_cart, _ in table_rows("teensy_gpio_pin_assignments.md", 5):
            if not re.fullmatch(r"P\d+", pin):
                continue
            self.assertEqual(HEADER[position], int(pin[1:]))
            use = normal if real_cart == "同左" else real_cart
            words = re.sub(r"カート /", "T_n", use).replace("カート ", "T_")
            signal = next(s for s in FIRMWARE if re.search(rf"\b{DOC_NAMES.get(s, s)}\b", words))
            documented[signal] = int(pin[1:])
        self.assertEqual(documented, FIRMWARE)

    def test_cart_wiring_table_matches_board(self):
        shifters = re.split(r"^### (U[12]) / .*$", (ROOT / "docs/real_cart_wiring.md").read_text(), flags=re.M)
        checked = 0
        for ref, section in zip(shifters[1::2], shifters[2::2]):
            for signal, teensy, a, b, cart in re.findall(
                r"^\| (/?[A-Z]+\d*) \| (\d+) \| (\d+) \| (\d+) \| (\d+) \|$", section, re.M
            ):
                net = signal.replace("/", "n")
                self.assertEqual(FIRMWARE[f"T_{net}"], int(teensy), signal)
                self.assertEqual(COMPONENTS[ref].pins[a], f"T_{net}", signal)
                self.assertEqual(COMPONENTS[ref].pins[b], f"C_{net}", signal)
                self.assertEqual(COMPONENTS["J_CART"].pins[cart], f"C_{net}", signal)
                checked += 1
        self.assertEqual(checked, 28)


class ButtonMatrix(unittest.TestCase):
    def test_board_and_doc_match_firmware(self):
        # poll() は SEL_DIR 側の 4 本、SEL_ACT 側の 4 本の順に読む
        read = re.findall(r"st\.(\w+) = !self\.in(\d)\.is_set", INPUT_RS)
        firmware = {
            name: (sel, f"BTN_IN{i}")
            for sel, half in (("BTN_SEL_DIR", read[:4]), ("BTN_SEL_ACT", read[4:]))
            for name, i in half
        }
        self.assertEqual(len(firmware), 8)

        board = {}
        for n in range(1, 9):
            switch, diode = COMPONENTS[f"SW{n}"], COMPONENTS[f"D{n}"]
            self.assertEqual(switch.pins["1"], diode.pins["1"])
            name = switch.value.removeprefix("SW_").lower()
            board["select" if name == "sel" else name] = (switch.pins["2"], diode.pins["2"])
        self.assertEqual(board, firmware)

        documented = {}
        for head, *cells in table_rows("teensy_button_wiring.md", 5):
            if sel := re.match(r"\*\*(SEL_\w+) \(pin(\d+)\)\*\*", head):
                self.assertEqual(FIRMWARE[f"BTN_{sel[1]}"], int(sel[2]))
                for i, cell in enumerate(cells):
                    documented[cell.split()[-1].lower()] = (f"BTN_{sel[1]}", f"BTN_IN{i}")
        self.assertEqual(documented, firmware)


# GPIO 表での呼び名がネット名と違う信号
DOC_NAMES = {
    "I2S_DATA": "TX_DATA",
    "I2S_BCLK": "TX_BCLK",
    "I2S_LRCLK": "LRCLK",
    "LCD_MOSI": "MOSI",
    "LCD_SCK": "SCK",
    "LCD_DC": "DC",
} | {f"BTN_{s}": s for s in ("SEL_DIR", "SEL_ACT", "IN0", "IN1", "IN2", "IN3")}

if __name__ == "__main__":
    unittest.main()
