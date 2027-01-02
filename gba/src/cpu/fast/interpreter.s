@ よく使う命令だけを実行する、Cortex-M7 用の解釈器。`super::fast` から呼ぶ。
@
@ 扱わない命令と番地に当たったら、その命令を実行する前の状態に戻して抜ける。続きは Rust で書いた
@ 解釈器が実行するので、ここに足りないものがあっても動作は変わらず、遅くなるだけになる。
@
@ レジスタの割り当て:
@   r4  実行中の命令            r5  次の命令 (ホストの番地)
@   r6  Cpu (先頭が regs、続きが Context)
@   r7  残り時間                r8  命令ごとの処理の表
@   r9  r5 に足すと、ゲームの r15 (ARM は命令 + 8、Thumb は命令 + 4) になる値
@   r10 命令を 1 つ取り込む時間  r11 フラグ (APSR の並び)
@   lr  Timing::data の、今のコードの行
@   r0-r3, r12 は命令の中だけで使う

.syntax unified
.thumb

@ Context の中身の位置。Rust 側の `Context` と合わせる
.equ CODE_BASE, 64
.equ CODE_SIZE, 68
.equ REFILL, 72
.equ REST, 76
.equ LEFT, 80
.equ FLAGS, 84
.equ DELTA, 88
.equ FETCH, 92
.equ DATA, 96 @ FETCH と続けて読む
.equ SEQ, 100
.equ NEXT_OP, 104
.equ LOADS, 112
.equ STORES, 368
@ 領域ごとの表の中身。WORD_* は番地を 2 ビット右へ回してから比べる
.equ PTR, 0
.equ WORD_MASK, 4
.equ WORD_LIMIT, 8
.equ MASK, 12

@ Timing::data の行
.equ LOAD16, 0x00
.equ LOAD32, 0x10
.equ STORE16, 0x20
.equ STORE32, 0x30

.equ PC, 60
.equ LR, 56
.equ SP, 52

@ ARM の表の後ろに続く表の位置
.equ READY_TABLE, 1024
.equ COND_TABLE, 1152

.section .text.gba_fast, "ax", %progbits

@ ---- 共通の部品 ----

@ r0 の番地を、領域の表で引く。r1 = 領域、r2 = 先頭、r0 = 語の番号。4 の倍数でない番地も slow へ
.macro WORD_AT table, slow
    ubfx r1, r0, #24, #4
    add r3, r6, r1, lsl #4
    ldrd r2, r12, [r3, #\table + PTR]
    ldr r3, [r3, #\table + WORD_LIMIT]
    and r0, r12, r0, ror #2
    cmp r0, r3
    bhs \slow
.endm

@ 半語とバイト用。r0 = バイト単位の位置
.macro BYTE_AT table, slow
    ubfx r1, r0, #24, #4
    add r3, r6, r1, lsl #4
    ldr r2, [r3, #\table + PTR]
    ldrd r3, r12, [r3, #\table + WORD_LIMIT]
    and r0, r0, r12
    cmp r0, r3, lsl #2
    bhs \slow
.endm

.macro LOAD_HALF_AT slow
    BYTE_AT LOADS, \slow
    lsls r3, r0, #31
    bne \slow
    @ カートリッジの時計の端子 (0xC4-0xC9) は Rust で読む
    sub r3, r0, #0xC4
    cmp r3, #6
    blo \slow
.endm

.macro STORE_HALF_AT slow
    BYTE_AT STORES, \slow
    lsls r3, r0, #31
    bne \slow
.endm

@ VRAM へのバイトの書き込みは半語になるので Rust で扱う
.macro STORE_BYTE_AT slow
    BYTE_AT STORES, \slow
    cmp r1, #4
    bhs \slow
.endm

@ 領域 r1 を 1 回読み書きした時間を引く
.macro SPEND_DATA access
    add r3, lr, r1
    ldrb r3, [r3, #\access]
    subs r7, r7, r3
.endm

@ 領域 r1 を r12 バイト続けて読み書きした時間を引く
.macro SPEND_MULTIPLE access
    ldr r3, [r6, #SEQ]
    ldrb r3, [r3, r1]
    subs r0, r12, #4
    lsrs r0, r0, #2
    mls r7, r3, r0, r7
    SPEND_DATA \access
.endm

@ r5 へ分岐する。コードの範囲から出るなら抜ける。
@ 範囲の終わりを読み越さないよう、残り時間を残りの命令の数までに抑え、あふれた分は REST に置く
.macro ENTER_BRANCH shift, leave
    ldrd r1, r2, [r6, #CODE_BASE]
    ldr r3, [r6, #REFILL]
    subs r0, r5, r1
    cmp r0, r2
    bhs \leave
    subs r2, r2, r0
    subs r7, r7, r3
    LIMIT_TIME \shift
.endm

@ 残り時間を、コードの残り r2 バイトの命令の数までに抑える
.macro LIMIT_TIME shift
    lsrs r2, r2, #\shift
    cmp r7, r2
    ble 77f
    ldr r1, [r6, #REST]
    subs r3, r7, r2
    add r1, r1, r3
    str r1, [r6, #REST]
    mov r7, r2
77:
.endm

@ 残り時間がなくなったとき、REST に置いた分があれば戻して続ける。なければ done へ
.macro RESUME shift, fetch, done
    ldr r1, [r6, #REST]
    cmp r1, #0
    beq \done
    adds r7, r7, r1
    mov r1, #0
    str r1, [r6, #REST]
    ble \done
    ldrd r1, r2, [r6, #CODE_BASE]
    subs r0, r5, r1
    cmp r0, r2
    bhs \done
    subs r2, r2, r0
    LIMIT_TIME \shift
    b \fetch
.endm

@ void gba_fast_run(Cpu*, u32 thumb): 抜けた理由を返す。1 なら分岐したところで、行き先の時間をまだ引いていない
.global gba_fast_run
.type gba_fast_run, %function
.thumb_func
gba_fast_run:
    push {r4-r11, lr}
    @ 書き戻す値などを置く所。r4-r11 と合わせて 8 の倍数にする
    sub sp, #12
    mov r6, r0
    ldr r5, [r6, #NEXT_OP]
    ldr r7, [r6, #LEFT]
    ldr r11, [r6, #FLAGS]
    ldr r9, [r6, #DELTA]
    ldr r10, [r6, #FETCH]
    ldr lr, [r6, #DATA]
    cbz r1, 1f
    ldr r8, =gba_fast_thumb_table
    b thumb_fetch
1:  ldr r8, =gba_fast_arm_table
    b arm_fetch

leave_branched:
    movs r0, #1
    b leave
.thumb_func
arm_slow:
    subs r5, r5, #4
    b 1f
arm_done:
    RESUME 2, arm_fetch, 1f
1:  movs r0, #0
    subs r5, r5, #4
    b leave
.thumb_func
thumb_slow:
    subs r5, r5, #2
    b 1f
thumb_done:
    RESUME 1, thumb_fetch, 1f
1:  movs r0, #0
    subs r5, r5, #2
leave:
    @ r15 には、次に実行する命令の番地を入れる
    add r1, r5, r9
    str r1, [r6, #PC]
    str r7, [r6, #LEFT]
    str r11, [r6, #FLAGS]
    add sp, #12
    pop {r4-r11, pc}

thumb_leave_branched:
    subs r5, r5, #2
    subs r7, r7, r10
    b leave_branched
arm_leave_branched:
    subs r5, r5, #4
    subs r7, r7, r10
    b leave_branched
.ltorg

@ ---- Thumb ----

.macro THUMB_NEXT
    subs r7, r7, r10
    ble thumb_done
    ldrh r4, [r5], #2
    lsrs r0, r4, #6
    ldr pc, [r8, r0, lsl #2]
.endm

.macro THUMB name
.balign 4
.global gba_t_\name
.thumb_func
gba_t_\name:
.endm

@ r0 と、命令の bit0-2 のレジスタ r2 へ書く
.macro THUMB_RD
    and r2, r4, #7
    str r0, [r6, r2, lsl #2]
.endm

@ r0 = Rs (bit3-5)
.macro THUMB_RS
    ubfx r0, r4, #3, #3
    ldr r0, [r6, r0, lsl #2]
.endm

thumb_fetch:
    ldrh r4, [r5], #2
    lsrs r0, r4, #6
    ldr pc, [r8, r0, lsl #2]

@ r5 へ分岐した後
thumb_branch:
    ENTER_BRANCH 1, thumb_leave_branched
    THUMB_NEXT

@ r0 のゲームの番地へ分岐する
thumb_branch_to:
    bic r0, r0, #1
    sub r5, r0, r9
    adds r5, r5, #2
    b thumb_branch

.macro THUMB_SHIFT name, op
THUMB \name
    THUMB_RS
    ubfx r1, r4, #6, #5
    msr apsr_nzcvq, r11
    \op r0, r0, r1
    mrs r11, apsr
    THUMB_RD
    THUMB_NEXT
.endm
THUMB_SHIFT lsl_imm, lsls
THUMB_SHIFT lsr_imm, lsrs
THUMB_SHIFT asr_imm, asrs

@ シフト量 0 の LSR と ASR は 32 を表す
.macro THUMB_SHIFT32 name, op
THUMB \name
    THUMB_RS
    msr apsr_nzcvq, r11
    \op r0, r0, #32
    mrs r11, apsr
    THUMB_RD
    THUMB_NEXT
.endm
THUMB_SHIFT32 lsr_32, lsrs
THUMB_SHIFT32 asr_32, asrs

.macro THUMB_ADD name, op
THUMB \name\()_reg
    THUMB_RS
    ubfx r1, r4, #6, #3
    ldr r1, [r6, r1, lsl #2]
    \op r0, r0, r1
    mrs r11, apsr
    THUMB_RD
    THUMB_NEXT
THUMB \name\()_imm3
    THUMB_RS
    ubfx r1, r4, #6, #3
    \op r0, r0, r1
    mrs r11, apsr
    THUMB_RD
    THUMB_NEXT
.endm
THUMB_ADD add, adds
THUMB_ADD sub, subs

@ 書き込むレジスタが表の番号で決まるので、レジスタごとに分ける
.irp rd, 0, 1, 2, 3, 4, 5, 6, 7
THUMB mov_imm_\rd
    uxtb r0, r4
    msr apsr_nzcvq, r11
    movs r0, r0
    mrs r11, apsr
    str r0, [r6, #\rd * 4]
    THUMB_NEXT
THUMB cmp_imm_\rd
    ldr r0, [r6, #\rd * 4]
    uxtb r1, r4
    cmp r0, r1
    mrs r11, apsr
    THUMB_NEXT
THUMB add_imm_\rd
    ldr r0, [r6, #\rd * 4]
    uxtb r1, r4
    adds r0, r0, r1
    mrs r11, apsr
    str r0, [r6, #\rd * 4]
    THUMB_NEXT
THUMB sub_imm_\rd
    ldr r0, [r6, #\rd * 4]
    uxtb r1, r4
    subs r0, r0, r1
    mrs r11, apsr
    str r0, [r6, #\rd * 4]
    THUMB_NEXT
.endr

@ Rd = Rd op Rs。keep はフラグの一部を残す命令
.macro THUMB_ALU name, op, keep=0, write=1
THUMB \name
    THUMB_RS
    and r2, r4, #7
    ldr r1, [r6, r2, lsl #2]
.if \keep
    msr apsr_nzcvq, r11
.endif
    \op r1, r1, r0
    mrs r11, apsr
.if \write
    str r1, [r6, r2, lsl #2]
.endif
    THUMB_NEXT
.endm
THUMB_ALU and, ands, 1
THUMB_ALU eor, eors, 1
THUMB_ALU orr, orrs, 1
THUMB_ALU bic, bics, 1
THUMB_ALU adc, adcs, 1
THUMB_ALU sbc, sbcs, 1
THUMB_ALU tst, ands, 1, 0
THUMB_ALU cmp, subs, 0, 0
THUMB_ALU cmn, adds, 0, 0

THUMB neg
    THUMB_RS
    rsbs r0, r0, #0
    mrs r11, apsr
    THUMB_RD
    THUMB_NEXT
THUMB mvn
    THUMB_RS
    msr apsr_nzcvq, r11
    mvns r0, r0
    mrs r11, apsr
    THUMB_RD
    THUMB_NEXT

@ 量は下位 8 ビット。0 と 32 以上の扱いは Cortex-M7 も同じ
.macro THUMB_ALU_SHIFT name, op
THUMB \name
    THUMB_RS
    and r2, r4, #7
    ldr r1, [r6, r2, lsl #2]
    msr apsr_nzcvq, r11
    \op r1, r1, r0
    mrs r11, apsr
    str r1, [r6, r2, lsl #2]
    subs r7, r7, #1
    THUMB_NEXT
.endm
THUMB_ALU_SHIFT alu_lsl, lsls
THUMB_ALU_SHIFT alu_lsr, lsrs
THUMB_ALU_SHIFT alu_asr, asrs
THUMB_ALU_SHIFT alu_ror, rors

@ r1 を掛ける数とする乗算の時間を r2 に求める
.macro MULTIPLY_CYCLES
    eor r2, r1, r1, asr #31
    orr r2, r2, #1
    clz r2, r2
    rsb r2, r2, #39
    lsrs r2, r2, #3
.endm

THUMB mul
    THUMB_RS
    and r3, r4, #7
    ldr r1, [r6, r3, lsl #2]
    MULTIPLY_CYCLES
    subs r7, r7, r2
    mul r0, r0, r1
    msr apsr_nzcvq, r11
    movs r0, r0
    mrs r11, apsr
    str r0, [r6, r3, lsl #2]
    THUMB_NEXT

.macro THUMB_HI
    add r0, r5, r9
    str r0, [r6, #PC]
    ubfx r0, r4, #3, #4
    ldr r0, [r6, r0, lsl #2]
    and r2, r4, #7
    ubfx r1, r4, #7, #1
    orr r2, r2, r1, lsl #3
.endm

THUMB hi_mov
    THUMB_HI
    cmp r2, #15
    beq thumb_branch_to
    str r0, [r6, r2, lsl #2]
    THUMB_NEXT
THUMB hi_add
    THUMB_HI
    ldr r1, [r6, r2, lsl #2]
    add r0, r0, r1
    cmp r2, #15
    beq thumb_branch_to
    str r0, [r6, r2, lsl #2]
    THUMB_NEXT
THUMB hi_cmp
    THUMB_HI
    ldr r1, [r6, r2, lsl #2]
    cmp r1, r0
    mrs r11, apsr
    THUMB_NEXT
@ ARM へ切り替わるときは Rust に任せる
THUMB bx
    ubfx r0, r4, #3, #4
    cmp r0, #15
    beq thumb_slow
    ldr r0, [r6, r0, lsl #2]
    lsls r1, r0, #31
    beq thumb_slow
    b thumb_branch_to

@ ---- Thumb のロードとストア。番地を r0 に求めてから、幅ごとの処理を続ける ----

.macro THUMB_ADDR_REG
    THUMB_RS
    ubfx r1, r4, #6, #3
    ldr r1, [r6, r1, lsl #2]
    add r0, r0, r1
.endm
.macro THUMB_ADDR_IMM shift
    THUMB_RS
    ubfx r1, r4, #6, #5
    add r0, r0, r1, lsl #\shift
.endm

.macro THUMB_LDR
    WORD_AT LOADS, thumb_slow
    ldr r0, [r2, r0, lsl #2]
    SPEND_DATA LOAD32
    THUMB_RD
    THUMB_NEXT
.endm
.macro THUMB_STR
    WORD_AT STORES, thumb_slow
    and r3, r4, #7
    ldr r3, [r6, r3, lsl #2]
    str r3, [r2, r0, lsl #2]
    SPEND_DATA STORE32
    THUMB_NEXT
.endm
.macro THUMB_LOAD op
    ldr\op r0, [r2, r0]
    SPEND_DATA LOAD16
    THUMB_RD
    THUMB_NEXT
.endm
.macro THUMB_STORE op
    and r3, r4, #7
    ldr r3, [r6, r3, lsl #2]
    str\op r3, [r2, r0]
    SPEND_DATA STORE16
    THUMB_NEXT
.endm

THUMB ldr_reg
    THUMB_ADDR_REG
    THUMB_LDR
THUMB ldr_imm
    THUMB_ADDR_IMM 2
    THUMB_LDR
THUMB str_reg
    THUMB_ADDR_REG
    THUMB_STR
THUMB str_imm
    THUMB_ADDR_IMM 2
    THUMB_STR
THUMB ldrh_reg
    THUMB_ADDR_REG
    LOAD_HALF_AT thumb_slow
    THUMB_LOAD h
THUMB ldrh_imm
    THUMB_ADDR_IMM 1
    LOAD_HALF_AT thumb_slow
    THUMB_LOAD h
THUMB ldsh_reg
    THUMB_ADDR_REG
    LOAD_HALF_AT thumb_slow
    THUMB_LOAD sh
THUMB ldrb_reg
    THUMB_ADDR_REG
    BYTE_AT LOADS, thumb_slow
    THUMB_LOAD b
THUMB ldrb_imm
    THUMB_ADDR_IMM 0
    BYTE_AT LOADS, thumb_slow
    THUMB_LOAD b
THUMB ldsb_reg
    THUMB_ADDR_REG
    BYTE_AT LOADS, thumb_slow
    THUMB_LOAD sb
THUMB strh_reg
    THUMB_ADDR_REG
    STORE_HALF_AT thumb_slow
    THUMB_STORE h
THUMB strh_imm
    THUMB_ADDR_IMM 1
    STORE_HALF_AT thumb_slow
    THUMB_STORE h
THUMB strb_reg
    THUMB_ADDR_REG
    STORE_BYTE_AT thumb_slow
    THUMB_STORE b
THUMB strb_imm
    THUMB_ADDR_IMM 0
    STORE_BYTE_AT thumb_slow
    THUMB_STORE b

.macro THUMB_RD_HIGH
    ubfx r2, r4, #8, #3
    str r0, [r6, r2, lsl #2]
.endm
THUMB ldr_pc
    add r0, r5, r9
    bic r0, r0, #2
    uxtb r1, r4
    add r0, r0, r1, lsl #2
    WORD_AT LOADS, thumb_slow
    ldr r0, [r2, r0, lsl #2]
    SPEND_DATA LOAD32
    THUMB_RD_HIGH
    THUMB_NEXT
.macro THUMB_ADDR_SP
    ldr r0, [r6, #SP]
    uxtb r1, r4
    add r0, r0, r1, lsl #2
.endm
THUMB ldr_sp
    THUMB_ADDR_SP
    WORD_AT LOADS, thumb_slow
    ldr r0, [r2, r0, lsl #2]
    SPEND_DATA LOAD32
    THUMB_RD_HIGH
    THUMB_NEXT
THUMB str_sp
    THUMB_ADDR_SP
    WORD_AT STORES, thumb_slow
    ubfx r3, r4, #8, #3
    ldr r3, [r6, r3, lsl #2]
    str r3, [r2, r0, lsl #2]
    SPEND_DATA STORE32
    THUMB_NEXT
THUMB add_pc
    add r0, r5, r9
    bic r0, r0, #2
    uxtb r1, r4
    add r0, r0, r1, lsl #2
    THUMB_RD_HIGH
    THUMB_NEXT
THUMB add_sp
    THUMB_ADDR_SP
    THUMB_RD_HIGH
    THUMB_NEXT
THUMB add_sp_imm
    ldr r0, [r6, #SP]
    and r1, r4, #0x7F
    lsls r2, r4, #24
    ite mi
    submi r0, r0, r1, lsl #2
    addpl r0, r0, r1, lsl #2
    str r0, [r6, #SP]
    THUMB_NEXT

@ 条件が成り立てば、レジスタ 1 つを転送して r2 を進める
.macro LOAD_IF cond, r
    itt \cond
    ldr\cond r3, [r2], #4
    str\cond r3, [r6, #\r * 4]
.endm
.macro STORE_IF cond, r
    itt \cond
    ldr\cond r3, [r6, #\r * 4]
    str\cond r3, [r2], #4
.endm
.macro PUSH_IF cond, r
    itt \cond
    ldr\cond r3, [r6, #\r * 4]
    str\cond r3, [r2, #-4]!
.endm
@ r4 の上位 8 ビットを上から順に調べる。シフトの C と N で 2 つずつ見る
.macro THUMB_LIST op, a, b, c, d, e, f, g, h
    lsls r4, r4, #1
    \op cs, \a
    \op mi, \b
    lsls r4, r4, #2
    \op cs, \c
    \op mi, \d
    lsls r4, r4, #2
    \op cs, \e
    \op mi, \f
    lsls r4, r4, #2
    \op cs, \g
    \op mi, \h
.endm

@ 積む先の領域の先頭から 9 語以上離れていれば、途中で領域を出ない
.macro THUMB_PUSH name, lr
THUMB \name
    lsls r4, r4, #24
.if \lr == 0
    beq thumb_slow
.endif
    ldr r0, [r6, #SP]
    WORD_AT STORES, thumb_slow
    cmp r0, #9
    blo thumb_slow
    add r2, r2, r0, lsl #2
    mov r0, r2
.if \lr
    ldr r3, [r6, #LR]
    str r3, [r2, #-4]!
.endif
    THUMB_LIST PUSH_IF, 7, 6, 5, 4, 3, 2, 1, 0
    subs r12, r0, r2
    ldr r3, [r6, #SP]
    subs r3, r3, r12
    str r3, [r6, #SP]
    SPEND_MULTIPLE STORE32
    THUMB_NEXT
.endm
THUMB_PUSH push, 0
THUMB_PUSH push_lr, 1

.macro THUMB_POP name, pc
THUMB \name
    lsls r4, r4, #24
.if \pc == 0
    beq thumb_slow
.endif
    ldr r0, [r6, #SP]
    WORD_AT LOADS, thumb_slow
    add r12, r0, #9
    cmp r12, r3
    bhi thumb_slow
    add r2, r2, r0, lsl #2
    mov r0, r2
    rbit r4, r4
    lsls r4, r4, #24
    THUMB_LIST LOAD_IF, 0, 1, 2, 3, 4, 5, 6, 7
.if \pc
    ldr r4, [r2], #4
.endif
    subs r12, r2, r0
    ldr r3, [r6, #SP]
    add r3, r3, r12
    str r3, [r6, #SP]
    SPEND_MULTIPLE LOAD32
.if \pc
    mov r0, r4
    b thumb_branch_to
.else
    THUMB_NEXT
.endif
.endm
THUMB_POP pop, 0
THUMB_POP pop_pc, 1

THUMB stmia
    ubfx r0, r4, #8, #3
    ldr r0, [r6, r0, lsl #2]
    WORD_AT STORES, thumb_slow
    add r12, r0, #8
    cmp r12, r3
    bhi thumb_slow
    @ 空のリストと、書き戻すレジスタを含むリストは Rust で扱う
    ubfx r12, r4, #8, #3
    lsr r3, r4, r12
    lsls r3, r3, #31
    bne thumb_slow
    lsls r4, r4, #24
    beq thumb_slow
    add r2, r2, r0, lsl #2
    mov r0, r2
    rbit r4, r4
    lsls r4, r4, #24
    THUMB_LIST STORE_IF, 0, 1, 2, 3, 4, 5, 6, 7
    subs r0, r2, r0
    ldr r3, [r6, r12, lsl #2]
    add r3, r3, r0
    str r3, [r6, r12, lsl #2]
    mov r12, r0
    SPEND_MULTIPLE STORE32
    THUMB_NEXT
THUMB ldmia
    ubfx r0, r4, #8, #3
    ldr r0, [r6, r0, lsl #2]
    WORD_AT LOADS, thumb_slow
    add r12, r0, #8
    cmp r12, r3
    bhi thumb_slow
    ubfx r12, r4, #8, #3
    lsr r3, r4, r12
    lsls r3, r3, #31
    bne thumb_slow
    lsls r4, r4, #24
    beq thumb_slow
    add r2, r2, r0, lsl #2
    mov r0, r2
    rbit r4, r4
    lsls r4, r4, #24
    THUMB_LIST LOAD_IF, 0, 1, 2, 3, 4, 5, 6, 7
    subs r0, r2, r0
    ldr r3, [r6, r12, lsl #2]
    add r3, r3, r0
    str r3, [r6, r12, lsl #2]
    mov r12, r0
    SPEND_MULTIPLE LOAD32
    THUMB_NEXT

.irp cond, eq, ne, cs, cc, mi, pl, vs, vc, hi, ls, ge, lt, gt, le
THUMB b\cond
    msr apsr_nzcvq, r11
    b\cond thumb_taken
    THUMB_NEXT
.endr
thumb_taken:
    sxtb r0, r4
    add r5, r5, r0, lsl #1
    adds r5, r5, #2
    b thumb_branch
THUMB b
    sbfx r0, r4, #0, #11
    add r5, r5, r0, lsl #1
    adds r5, r5, #2
    b thumb_branch
THUMB bl_hi
    sbfx r0, r4, #0, #11
    add r1, r5, r9
    add r0, r1, r0, lsl #12
    str r0, [r6, #LR]
    THUMB_NEXT
THUMB bl_lo
    add r1, r5, r9
    subs r1, r1, #2
    orr r1, r1, #1
    ldr r0, [r6, #LR]
    str r1, [r6, #LR]
    ubfx r1, r4, #0, #11
    add r0, r0, r1, lsl #1
    b thumb_branch_to
THUMB nop
    THUMB_NEXT

@ ---- ARM ----

.macro ARM_NEXT
    subs r7, r7, r10
    ble arm_done
    ldr r4, [r5], #4
    lsrs r0, r4, #20
    sub r0, r0, #0xE00
    cmp r0, #0xFF
    bhi arm_conditional
    ldr pc, [r8, r0, lsl #2]
.endm

.macro ARM name
.balign 4
.global gba_a_\name
.thumb_func
gba_a_\name:
.endm

arm_fetch:
    ldr r4, [r5], #4
    lsrs r0, r4, #20
    sub r0, r0, #0xE00
    cmp r0, #0xFF
    bhi arm_conditional
    ldr pc, [r8, r0, lsl #2]

arm_conditional:
    lsrs r0, r4, #28
    add r0, r8, r0, lsl #1
    ldrh r0, [r0, #COND_TABLE]
    lsr r1, r11, #28
    lsrs r0, r0, r1
    lsls r0, r0, #31
    beq 1f
    ubfx r0, r4, #20, #8
    ldr pc, [r8, r0, lsl #2]
1:  ARM_NEXT

arm_branch:
    ENTER_BRANCH 2, arm_leave_branched
    ARM_NEXT
arm_branch_to:
    bic r0, r0, #3
    sub r5, r0, r9
    adds r5, r5, #4
    b arm_branch

ARM bl
    add r0, r5, r9
    subs r0, r0, #4
    str r0, [r6, #LR]
ARM b
    sbfx r0, r4, #0, #24
    add r5, r5, r0, lsl #2
    adds r5, r5, #4
    b arm_branch

@ r15 を読む命令のために、値を入れておく
.macro SET_PC
    add r0, r5, r9
    str r0, [r6, #PC]
.endm

@ オペランド 2 の即値を r1 に求める。carry なら r11 の C も変える (N と Z は壊す)
.macro ARM_IMM carry
    ubfx r2, r4, #8, #4
    uxtb r1, r4
    lsls r2, r2, #1
.if \carry
    msr apsr_nzcvq, r11
    rors r1, r1, r2
    mrs r11, apsr
.else
    ror r1, r1, r2
.endif
.endm

@ データ処理命令の、オペランド 2 (r1) が決まった後の計算
@ kind: 2 なら結果と NZ だけを変える論理演算、1 なら NZCV を作る算術、0 ならキャリーも使う算術
.macro ARM_ALU op, s, kind, write, unary, rhs
.if \unary == 0
    ubfx r0, r4, #16, #4
    ldr r0, [r6, r0, lsl #2]
.endif
.if \write
    ubfx r3, r4, #12, #4
.endif
.if \kind == 0 || (\s && \kind == 2)
    msr apsr_nzcvq, r11
.endif
.ifc \op,rsb
.if \s
    subs r0, r1, r0
.else
    subs r0, r1, r0
.endif
.else
.if \unary
.if \s
    \op\()s r0, r1
.else
    \op r0, r1
.endif
.else
.if \s
    \op\()s r0, r0, r1
.else
    \op r0, r0, r1
.endif
.endif
.endif
.if \s
    mrs r11, apsr
.endif
.if \write
.if \s == 0
    cmp r3, #15
    beq arm_branch_to
.endif
    str r0, [r6, r3, lsl #2]
.endif
    ARM_NEXT
.endm

@ 即値の形、レジスタの形、シフト済みのオペランドから続ける形の 3 つを作る
.macro ARM_DP name, op, s, kind, write=1, unary=0
ARM \name\()_imm
.if \s
    @ r15 へ書いて CPSR も戻す形 (例外からの復帰) は Rust で扱う
    ubfx r3, r4, #12, #4
    cmp r3, #15
    beq arm_slow
.endif
.if \unary == 0
    SET_PC
.endif
.if \s && \kind == 2
    ARM_IMM 1
.else
    ARM_IMM 0
.endif
    ARM_ALU \op, \s, \kind, \write, \unary
ARM \name\()_reg
.if \s
    ubfx r3, r4, #12, #4
    cmp r3, #15
    beq arm_slow
.endif
    SET_PC
    @ シフトしない形だけを続けて処理する
    tst r4, #0xFF0
.if \s && \kind == 2
    bne arm_shift_carry
.else
    bne arm_shift
.endif
    and r1, r4, #15
    ldr r1, [r6, r1, lsl #2]
.global gba_a_\name\()_ready
.thumb_func
gba_a_\name\()_ready:
    ARM_ALU \op, \s, \kind, \write, \unary
.endm

ARM_DP and, and, 0, 2
ARM_DP ands, and, 1, 2
ARM_DP eor, eor, 0, 2
ARM_DP eors, eor, 1, 2
ARM_DP sub, sub, 0, 1
ARM_DP subs, sub, 1, 1
ARM_DP rsb, rsb, 0, 1
ARM_DP rsbs, rsb, 1, 1
ARM_DP add, add, 0, 1
ARM_DP adds, add, 1, 1
ARM_DP adc, adc, 0, 0
ARM_DP adcs, adc, 1, 0
ARM_DP sbc, sbc, 0, 0
ARM_DP sbcs, sbc, 1, 0
ARM_DP tst, and, 1, 2, 0
ARM_DP teq, eor, 1, 2, 0
ARM_DP cmp, sub, 1, 1, 0
ARM_DP cmn, add, 1, 1, 0
ARM_DP orr, orr, 0, 2
ARM_DP orrs, orr, 1, 2
ARM_DP mov, mov, 0, 2, 1, 1
ARM_DP movs, mov, 1, 2, 1, 1
ARM_DP bic, bic, 0, 2
ARM_DP bics, bic, 1, 2
ARM_DP mvn, mvn, 0, 2, 1, 1
ARM_DP mvns, mvn, 1, 2, 1, 1

@ 命令の bit4-11 のシフトを掛けて r1 に求め、命令ごとの続きへ移る
.macro ARM_SHIFT s, set
    ubfx r2, r4, #4, #8
    and r1, r4, #15
    lsls r3, r2, #31
    bne 5f
    ldr r1, [r6, r1, lsl #2]
    ubfx r3, r4, #5, #2
    lsrs r2, r2, #3
    beq 4f
3:
.if \set
    msr apsr_nzcvq, r11
.endif
    tbb [pc, r3]
6:  .byte (7f - 6b) / 2, (8f - 6b) / 2, (9f - 6b) / 2, (10f - 6b) / 2
7:  lsl\s r1, r1, r2
    b 11f
8:  lsr\s r1, r1, r2
    b 11f
9:  asr\s r1, r1, r2
    b 11f
10: ror\s r1, r1, r2
11:
.if \set
    mrs r11, apsr
.endif
    ubfx r0, r4, #20, #5
    add r0, r8, r0, lsl #2
    ldr pc, [r0, #READY_TABLE]
4:  @ 量 0 の LSR と ASR は 32、ROR は RRX を表す
    cmp r3, #3
    beq 12f
    movs r2, #32
    b 3b
12: msr apsr_nzcvq, r11
    rrx\s r1, r1
    b 11b
5:  @ 量をレジスタで指定する形
    lsls r3, r2, #28
    bmi arm_multiply_or_half
    ubfx r0, r4, #16, #4
    cmp r1, #15
    it ne
    cmpne r0, #15
    beq arm_slow
    ldr r1, [r6, r1, lsl #2]
    ubfx r2, r4, #8, #4
    ldrb r2, [r6, r2, lsl #2]
    ubfx r3, r4, #5, #2
    subs r7, r7, #1
    b 3b
.endm
.balign 4
arm_shift:
    ARM_SHIFT "", 0
.balign 4
arm_shift_carry:
    ARM_SHIFT s, 1

@ MRS、MSR、BX、SWP、BKPT のある所。レジスタの形で bit7 と bit4 が立つものは半語の転送
ARM misc
    ubfx r2, r4, #4, #8
    and r3, r2, #9
    cmp r3, #9
    bne arm_slow
    SET_PC
    b arm_multiply_or_half
ARM bx
    ubfx r2, r4, #4, #8
    and r3, r2, #9
    cmp r3, #9
    itt eq
    addeq r0, r5, r9
    streq r0, [r6, #PC]
    beq arm_multiply_or_half
    ubfx r0, r4, #4, #16
    movw r1, #0xFFF1
    cmp r0, r1
    bne arm_slow
    and r0, r4, #15
    cmp r0, #15
    beq arm_slow
    ldr r0, [r6, r0, lsl #2]
    lsls r1, r0, #31
    bne arm_slow
    b arm_branch_to

@ bit7 と bit4 が立つ、乗算と半語の転送。r15 は書いてある
arm_multiply_or_half:
    ubfx r3, r4, #5, #2
    cmp r3, #0
    bne arm_half
    ubfx r0, r4, #20, #8
    cmp r0, #16
    bhs arm_slow
    and r2, r0, #12
    cmp r2, #4
    beq arm_slow
    ubfx r1, r4, #8, #4
    and r0, r4, #15
    ldr r1, [r6, r1, lsl #2]
    ldr r0, [r6, r0, lsl #2]
    MULTIPLY_CYCLES
    subs r7, r7, r2
    lsls r3, r4, #8
    bmi arm_multiply_long
    mul r0, r0, r1
    lsls r3, r4, #10
    bpl 1f
    ubfx r1, r4, #12, #4
    ldr r1, [r6, r1, lsl #2]
    add r0, r0, r1
    subs r7, r7, #1
1:  ubfx r3, r4, #16, #4
    str r0, [r6, r3, lsl #2]
    lsls r3, r4, #11
    bpl 2f
    msr apsr_nzcvq, r11
    movs r0, r0
    mrs r11, apsr
2:  ARM_NEXT
arm_multiply_long:
    subs r7, r7, #1
    ubfx r3, r4, #16, #4
    ubfx r12, r4, #12, #4
    lsls r2, r4, #9
    ite mi
    smullmi r0, r1, r0, r1
    umullpl r0, r1, r0, r1
    lsls r2, r4, #10
    bpl 1f
    subs r7, r7, #1
    ldr r2, [r6, r12, lsl #2]
    adds r0, r0, r2
    ldr r2, [r6, r3, lsl #2]
    adcs r1, r1, r2
1:  str r1, [r6, r3, lsl #2]
    str r0, [r6, r12, lsl #2]
    lsls r2, r4, #11
    bpl 2f
    @ Z は 64 ビット全体、N は最上位ビット
    bic r11, r11, #0xC0000000
    and r2, r1, #0x80000000
    orr r11, r11, r2
    orrs r0, r0, r1
    it eq
    orreq r11, r11, #0x40000000
2:  ARM_NEXT

@ 番地と、書き戻す値 (r12 からスタックへ移す) を求める。先に足すなら番地も同じ値
.macro ARM_WRITE_BACK
    ldr r12, [sp]
    ubfx r3, r4, #16, #4
    str r12, [r6, r3, lsl #2]
.endm

arm_half:
    @ 読み込みは 3 種類、書き込みは半語だけ
    lsls r1, r4, #11
    bmi 1f
    cmp r3, #1
    bne arm_slow
1:  ubfx r1, r4, #12, #4
    cmp r1, #15
    beq arm_slow
    lsls r1, r4, #9
    ittt mi
    ubfxmi r1, r4, #8, #4
    andmi r2, r4, #15
    orrmi r1, r2, r1, lsl #4
    itt pl
    andpl r1, r4, #15
    ldrpl r1, [r6, r1, lsl #2]
    ubfx r0, r4, #16, #4
    ldr r0, [r6, r0, lsl #2]
    lsls r2, r4, #8
    ite mi
    addmi r1, r0, r1
    subpl r1, r0, r1
    str r1, [sp]
    lsls r2, r4, #7
    it mi
    movmi r0, r1
    lsls r2, r4, #11
    bpl arm_store_half
    ubfx r2, r4, #5, #2
    cmp r2, #2
    beq arm_load_signed_byte
    LOAD_HALF_AT arm_slow
    ldrh r0, [r2, r0]
    lsls r3, r4, #25
    it mi
    sxthmi r0, r0
arm_half_loaded:
    SPEND_DATA LOAD16
    @ 後から足す形は必ず、先に足す形は bit21 が立てば書き戻す。読んだ値のほうが優先
    eor r3, r4, #1 << 24
    tst r3, #(1 << 24) | (1 << 21)
    beq 2f
    ARM_WRITE_BACK
2:  ubfx r3, r4, #12, #4
    str r0, [r6, r3, lsl #2]
    ARM_NEXT
arm_load_signed_byte:
    BYTE_AT LOADS, arm_slow
    ldrsb r0, [r2, r0]
    b arm_half_loaded
arm_store_half:
    STORE_HALF_AT arm_slow
    ubfx r3, r4, #12, #4
    ldr r3, [r6, r3, lsl #2]
    strh r3, [r2, r0]
    SPEND_DATA STORE16
    eor r3, r4, #1 << 24
    tst r3, #(1 << 24) | (1 << 21)
    beq 2f
    ARM_WRITE_BACK
2:  ARM_NEXT

@ 1 語か 1 バイトの転送。P (先に足す)、U (足すか引くか)、W (書き戻し) の組ごとに分ける
.macro ARM_TRANSFER_BODY pre, up, load, byte, wb
    ubfx r0, r4, #16, #4
    ldr r0, [r6, r0, lsl #2]
.if \pre
.if \up
    add r0, r0, r1
.else
    subs r0, r0, r1
.endif
.if \wb
    str r0, [sp]
.endif
.else
.if \up
    add r1, r0, r1
.else
    subs r1, r0, r1
.endif
    str r1, [sp]
.endif
.if \load
.if \byte
    BYTE_AT LOADS, arm_slow
    ldrb r0, [r2, r0]
    SPEND_DATA LOAD16
.else
    WORD_AT LOADS, arm_slow
    ldr r0, [r2, r0, lsl #2]
    SPEND_DATA LOAD32
.endif
.if \wb
    ARM_WRITE_BACK
.endif
    ubfx r3, r4, #12, #4
    cmp r3, #15
    beq arm_branch_to
    str r0, [r6, r3, lsl #2]
.else
.if \byte
    STORE_BYTE_AT arm_slow
    ubfx r3, r4, #12, #4
    cmp r3, #15
    beq arm_slow
    ldr r3, [r6, r3, lsl #2]
    strb r3, [r2, r0]
    SPEND_DATA STORE16
.else
    WORD_AT STORES, arm_slow
    ubfx r3, r4, #12, #4
    cmp r3, #15
    beq arm_slow
    ldr r3, [r6, r3, lsl #2]
    str r3, [r2, r0, lsl #2]
    SPEND_DATA STORE32
.endif
.if \wb
    ARM_WRITE_BACK
.endif
.endif
    ARM_NEXT
.endm
.macro ARM_TRANSFER name, pre, up, load, byte, wb
ARM \name\()_imm
    SET_PC
    ubfx r1, r4, #0, #12
    ARM_TRANSFER_BODY \pre, \up, \load, \byte, \wb
ARM \name\()_reg
    SET_PC
    and r1, r4, #15
    ldr r1, [r6, r1, lsl #2]
    ubfx r2, r4, #4, #8
    cbz r2, 2f
    @ LSL で量が 1 以上のものだけを扱う
    tst r2, #7
    bne arm_slow
    lsrs r2, r2, #3
    lsls r1, r1, r2
2:  ARM_TRANSFER_BODY \pre, \up, \load, \byte, \wb
.endm
.macro ARM_TRANSFERS name, load, byte
ARM_TRANSFER \name\()_da, 0, 0, \load, \byte, 1
ARM_TRANSFER \name\()_ia, 0, 1, \load, \byte, 1
ARM_TRANSFER \name\()_db, 1, 0, \load, \byte, 0
ARM_TRANSFER \name\()_ib, 1, 1, \load, \byte, 0
ARM_TRANSFER \name\()_dbw, 1, 0, \load, \byte, 1
ARM_TRANSFER \name\()_ibw, 1, 1, \load, \byte, 1
.endm
ARM_TRANSFERS ldr, 1, 0
ARM_TRANSFERS str, 0, 0
ARM_TRANSFERS ldrb, 1, 1
ARM_TRANSFERS strb, 0, 1

@ LDM と STM。up なら番号の若い順に番地を増やし、そうでなければ大きい順に減らす
.macro ARM_BLOCK name, load, pre, up, wb
ARM \name
    @ 空のリストと、r15 を書き込むリストは Rust で扱う
    lsls r3, r4, #16
    beq arm_slow
.if \load == 0
    bmi arm_slow
.endif
    ubfx r0, r4, #16, #4
.if \wb
    @ 読み込むレジスタに土台があれば、読んだ値が残る。書き込むときは Rust で扱う
    lsr r3, r4, r0
    lsls r3, r3, #31
    bne arm_slow
.endif
    ldr r0, [r6, r0, lsl #2]
.if \load
    WORD_AT LOADS, arm_slow
.else
    WORD_AT STORES, arm_slow
.endif
.if \up
    add r12, r0, #17
    cmp r12, r3
    bhi arm_slow
.else
    cmp r0, #17
    blo arm_slow
.endif
    add r2, r2, r0, lsl #2
.if \pre == \up
    adds r2, r2, #4
.endif
    str r2, [sp]
    str r1, [sp, #4]
.if \up
    uxth r0, r4
    rbit r0, r0
    mov r3, r6
.else
    lsls r0, r4, #16
    add r3, r6, #64
.endif
2:  clz r1, r0
    lsls r0, r0, r1
.if \up
    add r3, r3, r1, lsl #2
.else
    sub r3, r3, r1, lsl #2
.endif
    @ 4 つ続く所はまとめて移す
5:  cmp r0, #0xF0000000
    blo 3f
.if \load
.if \up
    ldm r2!, {r1, r10, r12, lr}
    stm r3!, {r1, r10, r12, lr}
.else
    ldmdb r2!, {r1, r10, r12, lr}
    stmdb r3!, {r1, r10, r12, lr}
.endif
.else
.if \up
    ldm r3!, {r1, r10, r12, lr}
    stm r2!, {r1, r10, r12, lr}
.else
    ldmdb r3!, {r1, r10, r12, lr}
    stmdb r2!, {r1, r10, r12, lr}
.endif
.endif
    lsls r0, r0, #4
    bmi 5b
    bne 2b
    b 6f
3:
.if \load
.if \up
    ldr r12, [r2], #4
    str r12, [r3], #4
.else
    ldr r12, [r2, #-4]!
    str r12, [r3, #-4]!
.endif
.else
.if \up
    ldr r12, [r3], #4
    str r12, [r2], #4
.else
    ldr r12, [r3, #-4]!
    str r12, [r2, #-4]!
.endif
.endif
    lsls r0, r0, #1
    bmi 3b
    bne 2b
6:  ldrd r10, lr, [r6, #FETCH]
    ldrd r12, r1, [sp]
.if \wb
    ubfx r0, r4, #16, #4
    ldr r3, [r6, r0, lsl #2]
    subs r2, r2, r12
    add r3, r3, r2
    str r3, [r6, r0, lsl #2]
.else
    subs r2, r2, r12
.endif
.if \up
    mov r12, r2
.else
    rsb r12, r2, #0
.endif
.if \load
    SPEND_MULTIPLE LOAD32
    lsls r0, r4, #16
    bpl 4f
    ldr r0, [r6, #PC]
    b arm_branch_to
4:
.else
    SPEND_MULTIPLE STORE32
.endif
    ARM_NEXT
.endm
.macro ARM_BLOCKS name, load
ARM_BLOCK \name\()_da, \load, 0, 0, 0
ARM_BLOCK \name\()_daw, \load, 0, 0, 1
ARM_BLOCK \name\()_ia, \load, 0, 1, 0
ARM_BLOCK \name\()_iaw, \load, 0, 1, 1
ARM_BLOCK \name\()_db, \load, 1, 0, 0
ARM_BLOCK \name\()_dbw, \load, 1, 0, 1
ARM_BLOCK \name\()_ib, \load, 1, 1, 0
ARM_BLOCK \name\()_ibw, \load, 1, 1, 1
.endm
ARM_BLOCKS ldm, 1
ARM_BLOCKS stm, 0
.size gba_fast_run, . - gba_fast_run
