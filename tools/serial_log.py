#!/usr/bin/env python3
"""Teensy の USB シリアルログを WSL2 から読む。

    python3 tools/serial_log.py              # 異常だけを表示
    python3 tools/serial_log.py --all        # 毎秒の負荷もすべて表示
    python3 tools/serial_log.py --port COM5 --seconds 60

WSL2 からは USB デバイスが直接見えないので、Windows 側の PowerShell に COM ポートを読ませる。
"""

import argparse
import re
import subprocess
import sys

# teensy/src/gba_display.rs が毎秒出す行。GB 版は負荷を出さない。
STATS = re.compile(r"fps \| load avg \d+% peak (\d+)% \| drops (\d+)")

# ボーレートは USB CDC では無視されるが、SerialPort の引数としては必要。
READER = """
$port = New-Object System.IO.Ports.SerialPort '{port}', 115200
$port.ReadTimeout = 2000
$port.Open()
$timer = [System.Diagnostics.Stopwatch]::StartNew()
while ($port.IsOpen -and ({seconds} -eq 0 -or $timer.Elapsed.TotalSeconds -lt {seconds})) {{
  try {{ [Console]::Out.WriteLine($port.ReadLine()) }} catch [System.TimeoutException] {{}}
}}
"""


def is_worth_showing(line):
    """予算内に収まった負荷の行だけを隠す。書式の違う行は見落とさないよう常に出す。"""
    stats = STATS.search(line)
    return not stats or int(stats[1]) > 100 or int(stats[2]) > 0


def powershell(script):
    return ["powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", script]


def find_port():
    listing = subprocess.run(
        powershell("[System.IO.Ports.SerialPort]::GetPortNames()"), capture_output=True, text=True, check=True
    )
    ports = sorted(set(listing.stdout.split()) - {"COM1"})  # COM1 は PC 本体のポート
    if len(ports) != 1:
        sys.exit(f"Teensy のポートを決められない (候補: {ports or 'なし'})。接続を確かめるか --port で指定する")
    return ports[0]


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--port", help="COM ポート名。書き込み直すと変わることがあるので、省略すると探す")
    parser.add_argument("--seconds", type=int, default=0, help="読む秒数 (0 なら止めるまで)")
    parser.add_argument("--all", action="store_true", help="予算内の負荷の行も表示する")
    args = parser.parse_args()

    script = READER.format(port=args.port or find_port(), seconds=args.seconds)
    with subprocess.Popen(powershell(script), stdout=subprocess.PIPE, text=True, errors="replace") as reader:
        for line in reader.stdout:
            if args.all or is_worth_showing(line):
                print(line.rstrip(), flush=True)
    sys.exit(reader.returncode)


if __name__ == "__main__":
    main()
