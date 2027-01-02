//! [SingleStepTests/sm83](https://github.com/SingleStepTests/sm83) の、1 命令ごとの検証データとの比較。
//!
//! 厳密モデルと高速パスは演算の関数を共有するため、両者の突き合わせでは見つからない誤りを見つける。
//! データは Ares から作られたもので、実機の記録ではない。食い違ったら、資料で実機の動作を調べてから直す。
//!
//! データが大きいため `tools/conformance.sh` が取得して実行する。

use super::Cpu;
use crate::mmu::MemoryBus;
use serde_json::Value;

/// データの前提と同じ、レジスタなどの割り当てがない 64KB の RAM。
struct FlatRam(Vec<u8>);

impl MemoryBus for FlatRam {
    fn read(&self, addr: u16) -> u8 {
        self.0[addr as usize]
    }
    fn write(&mut self, addr: u16, val: u8) {
        self.0[addr as usize] = val;
    }
    fn bootrom_active(&self) -> bool {
        false
    }
    fn read_stable(&self, addr: u16) -> Option<u8> {
        Some(self.read(addr))
    }
    fn write_stable(&mut self, addr: u16, val: u8) -> bool {
        self.write(addr, val);
        true
    }
    // データの `ie` は IE レジスタの値ではないので使わず、割り込みは起こさない
    fn if_(&self) -> u8 {
        0
    }
    fn acknowledge_irq(&mut self, _: u8) {}
    fn ie(&self) -> u8 {
        0
    }
    fn speed_switch_requested(&self) -> bool {
        false
    }
    fn perform_speed_switch(&mut self) {}
    fn on_halt(&mut self) {}
    fn on_unhalt(&mut self) {}
}

fn num(v: &Value) -> u16 {
    v.as_u64().and_then(|n| n.try_into().ok()).expect("16bit の数値ではない")
}

/// AF, BC, DE, HL, SP, PC
fn registers(state: &Value) -> [u16; 6] {
    let pair = |hi, lo| num(&state[hi]) << 8 | num(&state[lo]);
    [pair("a", "f"), pair("b", "c"), pair("d", "e"), pair("h", "l"), num(&state["sp"]), num(&state["pc"])]
}

fn memory(state: &Value) -> impl Iterator<Item = (u16, u8)> {
    state["ram"].as_array().unwrap().iter().map(|cell| (num(&cell[0]), num(&cell[1]) as u8))
}

/// 1 件を実行し、期待する状態と違えば理由を返す。高速パスが扱わない命令なら `Ok(false)`。
fn run(case: &Value, ram: &mut FlatRam, fast: bool) -> Result<bool, String> {
    let (initial, last) = (&case["initial"], &case["final"]);
    for (addr, val) in memory(initial) {
        ram.write(addr, val);
    }
    let mut cpu = Cpu::new();
    let [af, bc, de, hl, sp, pc] = registers(initial);
    cpu.regs.write_af(af);
    cpu.regs.write_bc(bc);
    cpu.regs.write_de(de);
    cpu.regs.write_hl(hl);
    (cpu.regs.sp, cpu.regs.pc) = (sp, pc);
    cpu.ime = num(&initial["ime"]) == 1;
    cpu.fetch(ram);
    let opcode = cpu.opcode;

    let expected_cycles = case["cycles"].as_array().unwrap().len() as u32;
    let mut cycles = 0;
    if fast {
        cycles = cpu.run_fast(ram, expected_cycles, false);
        if cycles == 0 {
            return Ok(false);
        }
    } else {
        while cycles == 0 || !cpu.is_done() {
            cpu.emulate_cycle(ram);
            cycles += 1;
        }
    }

    let mut actual = cpu.snapshot();
    // 次の命令を先読みした分、PC が 1 進んでいる
    actual[5] = actual[5].wrapping_sub(1);
    let expected = registers(last);
    if actual != expected {
        return Err(format!("レジスタ {actual:04x?}、期待値 {expected:04x?}"));
    }
    // HALT と STOP のデータは、止まっている間のサイクルも含む
    if cycles != expected_cycles && !matches!(opcode, 0x10 | 0x76) {
        return Err(format!("{cycles} サイクル、期待値 {expected_cycles}"));
    }
    // `ei` は EI の直後だけ 1 になる。すでに割り込みが許可されていれば、遅延は意味を持たない
    let ime = num(&last["ime"]) == 1;
    let ei_delay = !ime && last.get("ei").is_some_and(|ei| num(ei) == 1);
    if (cpu.ime, cpu.ei_delay) != (ime, ei_delay) {
        return Err(format!("IME {}、EI の遅延 {}", cpu.ime, cpu.ei_delay));
    }
    match memory(last).find(|&(addr, val)| ram.read(addr) != val) {
        Some((addr, val)) => Err(format!("{addr:#06x} が {:#04x}、期待値 {val:#04x}", ram.read(addr))),
        None => Ok(true),
    }
}

#[test]
#[ignore = "データの取得が要るので tools/conformance.sh から実行する"]
fn every_instruction_matches_single_step_tests() {
    let dir = std::env::var("SM83_TESTS").expect("SM83_TESTS にデータのディレクトリを指定する");
    let mut paths: Vec<_> = std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().path()).collect();
    paths.sort();
    // 未定義の 11 個と CB を除く 244 個と、CB に続く 256 個
    assert_eq!(paths.len(), 500);

    let mut ram = FlatRam(vec![0; 0x1_0000]);
    let mut failures = vec![];
    for path in paths {
        let name = path.file_stem().unwrap().to_str().unwrap();
        let cases: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for fast in [false, true] {
            let results: Vec<_> =
                cases.as_array().unwrap().iter().map(|case| (case, run(case, &mut ram, fast))).collect();
            let failed = results.iter().filter(|(_, result)| result.is_err()).count();
            if let Some((case, Err(reason))) = results.iter().find(|(_, result)| result.is_err()) {
                failures.push(format!("fast={fast} {failed} 件、最初は {}: {reason}", case["name"]));
            }
            // STOP・HALT・EI 以外は、どれかの件で高速パスが実行されていること
            let ran = results.iter().any(|(_, result)| !matches!(result, Ok(false)));
            assert!(ran || matches!(name, "10" | "76" | "fb"), "fast={fast} {name} が 1 件も実行されていない");
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
