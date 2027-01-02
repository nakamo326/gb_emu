@ 描画の、1 ラインに何度も通る処理。Cortex-M7 の命令で 4 画素ずつ進める。`simd` から呼ぶ。
@
@ 画素は 1 バイトで、0 が透明。`usub8` は、バイトごとに借りが出なかった所の GE フラグを立てるので、
@ 1 を引けば 0 でない所、0 から引けば 0 の所が分かる。`sel` は GE の立つ所だけ 1 つ目を選ぶ。

.syntax unified
.thumb
.section .text.gba_render, "ax", %progbits

.equ SECOND, 264
.equ TAG, 528

@ r9 に 4bit ずつ並んだ 8 画素を、1 バイトずつに広げて r8 と r9 に置く
.macro WIDEN tmp
    uxtb16 \tmp, r9, ror #8
    uxtb16 r9, r9
    pkhbt r8, r9, \tmp, lsl #16
    pkhtb r9, \tmp, r9, asr #16
    orr r8, r8, r8, lsl #4
    orr r9, r9, r9, lsl #4
    bic r8, r8, #0xF0F0F0F0
    bic r9, r9, #0xF0F0F0F0
.endm

@ 4bit のタイルの行を並べて描く。
@
@   r0  タイルマップの項目      r1  項目の終わり        r2  書き込む先
@   r3  タイルの行 (そのまま)    r4  タイルの行 (上下反転)
@   r5  0x01010101            r6  重ねる画素の tag
@   r7  項目                  r8, r9  左右の 4 画素     r10 パレットの番号
@   r11, r12, lr  計算用

@ 手前だけを残す行へ、4 画素を重ねる
.macro PUT_TOP pixels, at
    usub8 r11, \pixels, r5
    ldr r12, [r2, #\at]
    orr \pixels, \pixels, r10, lsl #4
    sel r12, \pixels, r12
    str r12, [r2, #\at]
.endm

@ 手前から 2 層を残す行へ、4 画素を重ねる。`simd::push_layer` と同じ
.macro PUT_LAYER pixels, at
    usub8 r7, \pixels, r5
    ldr r12, [r2, #TAG + \at]
    ldr r11, [r2, #\at]
    and r7, r12, r5, lsl #2
    ldr lr, [r2, #SECOND + \at]
    orr r7, r6, r7, lsl #1
    orr \pixels, \pixels, r10, lsl #4
    sel lr, r11, lr
    sel r12, r7, r12
    sel r11, \pixels, r11
    str lr, [r2, #SECOND + \at]
    str r12, [r2, #TAG + \at]
    str r11, [r2, #\at]
.endm

.macro TILES name, put
.global \name
.type \name, %function
.thumb_func
\name:
    push {r4-r11, lr}
    ldrd r4, r5, [sp, #36]
    ldr r6, [sp, #44]
    b 1f
.balign 4
3:  adds r2, r2, #8
    cmp r0, r1
    beq 4f
1:  ldrh r7, [r0], #2
    ubfx r8, r7, #0, #10
    lsls r9, r7, #20
    ite mi
    addmi r8, r4, r8, lsl #5
    addpl r8, r3, r8, lsl #5
    ldr r9, [r8]
    cmp r9, #0
    beq 3b
    WIDEN r11
    lsls r11, r7, #21
    bpl 2f
    rev r11, r8
    rev r8, r9
    mov r9, r11
2:  ubfx r10, r7, #12, #4
    mul r10, r10, r5
    \put r8, 0
    \put r9, 4
    adds r2, r2, #8
    cmp r0, r1
    bne 1b
4:  pop {r4-r11, pc}
.size \name, . - \name
.endm

@ void (entries, end, line, rows, flipped_rows, 0x01010101, tag)
TILES gba_render_tiles_top, PUT_TOP
TILES gba_render_tiles_layers, PUT_LAYER

@ 回転しない OBJ の 1 行。
@
@   r0  OBJ のタイル           r1  タイルの位置        r2  次のタイルまでの差 (負なら左右反転)
@   r3  残りの数。画素があれば bit31 を立てる
@   r4  書き込む先。番号の KEY 後ろに優先度がある
@   r5  この優先度以上の画素より手前                  r6  0
@   r7  計算用                r8, r9  左右の 4 画素
@   r10 パレットの番号         r11 優先度               r12, lr  計算用

.equ KEY, 264

.macro OBJ_PUT pixels, at
    ldr r12, [r4, #KEY + \at]
    ldr lr, [r4, #\at]
    usub8 r7, r12, r5
    sel \pixels, \pixels, r6
    usub8 r7, r6, \pixels
    orr \pixels, \pixels, r10
    sel lr, lr, \pixels
    sel r12, r12, r11
    str lr, [r4, #\at]
    str r12, [r4, #KEY + \at]
.endm

.macro OBJ name, bpp8
.global \name
.type \name, %function
.thumb_func
\name:
    push {r4-r11, lr}
    add r7, sp, #36
    ldm r7, {r4, r5, r10, r11}
    movs r6, #0
.balign 4
1:
.if \bpp8
    add r7, r0, r1
    ldrd r8, r9, [r7]
    add r1, r1, r2
    orrs r7, r8, r9
    ubfx r1, r1, #0, #15
    beq 3f
.else
    ldr r9, [r0, r1]
    add r1, r1, r2
    ubfx r1, r1, #0, #15
    cmp r9, #0
    beq 3f
    WIDEN r7
.endif
    orr r3, r3, #0x80000000
    cmp r2, #0
    bge 2f
    rev r7, r8
    rev r8, r9
    mov r9, r7
2:  OBJ_PUT r8, 0
    OBJ_PUT r9, 4
3:  subs r3, r3, #1
    add r4, r4, #8
    lsls r7, r3, #1
    bne 1b
    lsrs r0, r3, #31
    pop {r4-r11, pc}
.size \name, . - \name
.endm

@ u32 (tiles, offset, step, count, line, in_front_of, bank, key)
OBJ gba_render_obj_4bpp, 0
OBJ gba_render_obj_8bpp, 1

@ 行の番号から色を引く。OBJ の見える画素は OBJ の番号から引く。
@
@   r0  行の番号      r1  書き込む先    r2  パレット      r3  行の終わり
@   r4-r9, r12, lr  計算用

.macro COLORS4 index, a, b, c, out
    uxtb \a, \index
    ubfx \b, \index, #8, #8
    ldrh \a, [r2, \a, lsl #1]
    ldrh \b, [r2, \b, lsl #1]
    ubfx \c, \index, #16, #8
    lsr \out, \index, #24
    ldrh \c, [r2, \c, lsl #1]
    ldrh \out, [r2, \out, lsl #1]
    orr \a, \a, \b, lsl #16
    orr \out, \c, \out, lsl #16
.endm

@ void (index, out, pal, end)
.global gba_render_colors
.type gba_render_colors, %function
.thumb_func
gba_render_colors:
    push {r4-r9, lr}
.balign 4
1:
.rept 2
    ldrd r4, r5, [r0], #8
    COLORS4 r4, r6, r7, r8, r9
    strd r6, r9, [r1], #8
    COLORS4 r5, r6, r7, r8, r9
    strd r6, r9, [r1], #8
.endr
    cmp r0, r3
    bne 1b
    pop {r4-r9, pc}
.size gba_render_colors, . - gba_render_colors

@ OBJ の見える区画で、優先度が `key` の画素がある所を 0 にする。
@ void (line, objs, blocks, key)。半透明かどうかの bit0 は比べない
.global gba_render_hide_under_objs
.type gba_render_hide_under_objs, %function
.thumb_func
gba_render_hide_under_objs:
    push {r4-r9, lr}
    rbit r4, r2
    mov r5, #0x80000000
    mov r12, #0
    add r1, r1, #KEY
1:  clz r6, r4
    lsr r7, r5, r6
    add lr, r1, r6, lsl #3
    add r2, r0, r6, lsl #3
    ldrd r8, r9, [lr]
    eor r8, r8, r3
    eor r9, r9, r3
    bic r8, r8, #0x01010101
    bic r9, r9, #0x01010101
    bics r4, r4, r7
    ldrd r6, r7, [r2]
    usub8 r8, r12, r8
    sel r6, r12, r6
    usub8 r9, r12, r9
    sel r7, r12, r7
    strd r6, r7, [r2]
    bne 1b
    pop {r4-r9, pc}
.size gba_render_hide_under_objs, . - gba_render_hide_under_objs

@ 行の番号が 0 の画素のうち、OBJ の番号が 0 でない所に OBJ の色を置く。
@ void (line, objs, blocks, pal, out)
.macro OBJ_COLORS at
    ldr r6, [r8, #\at]
    ldr r7, [r9, #\at]
    usub8 r6, r12, r6
    sel r6, r7, r12
    cbz r6, 9f
.irp n, 0, 1, 2, 3
    ubfx r7, r6, #8 * \n, #8
    cbz r7, 8f
    ldrh r7, [r3, r7, lsl #1]
    strh r7, [lr, #2 * (\at + \n)]
8:
.endr
9:
.endm

.global gba_render_obj_colors
.type gba_render_obj_colors, %function
.thumb_func
gba_render_obj_colors:
    push {r4-r9, lr}
    rbit r4, r2
    ldr r2, [sp, #28]
    mov r5, #0x80000000
    mov r12, #0
1:  clz r6, r4
    lsr r7, r5, r6
    add r8, r0, r6, lsl #3
    add r9, r1, r6, lsl #3
    add lr, r2, r6, lsl #4
    bic r4, r4, r7
    OBJ_COLORS 0
    OBJ_COLORS 4
    cmp r4, #0
    bne 1b
    pop {r4-r9, pc}
.size gba_render_obj_colors, . - gba_render_obj_colors

@ 色特殊効果。RGB565 の色だけを扱う。式は `render::spread` と `render::pack` と同じ。
@
@   r0  一番手前の層の番号。SECOND と TAG の後ろに 2 番目の層と tag がある
@   r1  書き込む先    r2  パレット      r5  離して置いた 3 色のビット
@   r8  行の終わり    r9, r10  左右の 4 画素の、効果の掛かる所の bit0
@   r11, r12  計算用

@ 離して置いた r11 を出力形式へ戻して書く
.macro STORE_COLOR at
    orr r11, r11, r11, lsr #16
    and r12, r11, #0x400
    orr r11, r11, r12, lsr #5
    strh r11, [r1, #2 * (\at)]
.endm

.macro BLEND_PIXEL bits, n, at, clamp
    tst \bits, #(1 << (8 * \n))
    beq 9f
    ldrb r11, [r0, #SECOND + \at]
    cmp r11, #0
    bne 7f
    mov r12, #\at
    bl behind_empty
7:  ldrh r11, [r2, r11, lsl #1]
    ldrh r12, [r1, #2 * (\at)]
    orr r11, r11, r11, lsl #16
    orr r12, r12, r12, lsl #16
    and r11, r11, r5
    and r12, r12, r5
    mul r11, r11, r7
    mla r11, r12, r6, r11
.if \clamp
    and r12, r3, r11, lsr #4
    sub r12, r12, r12, lsr #5
    orr r11, r12, r11, lsr #4
    and r11, r11, r5
.else
    and r11, r5, r11, lsr #4
.endif
    STORE_COLOR \at
9:
.endm

@ r6 と r7 は手前と奥の係数、r3 は 31 を超えた色を見つけるビット、r4 はαブレンドの第 1 対象の tag。
@ [sp] は r0 から OBJ の番号の行までの差で、OBJ がなければ 0。
.macro BLEND clamp
.balign 4
1:  ldrd r9, r10, [r0, #TAG]
    and r11, r9, r4
    and r12, r10, r4
    orr r11, r11, r11, lsr #1
    orr r12, r12, r12, lsr #1
    and r9, r11, r9, lsr #3
    and r10, r12, r10, lsr #3
    orr r11, r9, r10
    tst r11, #0x01010101
    bne 3f
2:  adds r0, r0, #8
    adds r1, r1, #16
    cmp r0, r8
    bne 1b
    b 4f
3:
.irp n, 0, 1, 2, 3
    BLEND_PIXEL r9, \n, \n, \clamp
.endr
.irp n, 0, 1, 2, 3
    BLEND_PIXEL r10, \n, \n + 4, \clamp
.endr
    b 2b
4:
.endm

@ void (top, out, pal, obj_delta, blends, spread, eva, evb, end)
.global gba_render_blend
.type gba_render_blend, %function
.thumb_func
gba_render_blend:
    push {r3-r11, lr}
    add r12, sp, #40
    ldm r12, {r4-r8}
    movw r3, #0x0020
    movt r3, #0x0801
    add r12, r6, r7
    cmp r12, #16
    bhi 5f
    BLEND 0
    pop {r3-r11, pc}
5:  BLEND 1
    pop {r3-r11, pc}

@ 2 番目の層の番号が 0 のとき、`r0 + r12` の画素の奥にある OBJ かバックドロップの番号を r11 に返す
behind_empty:
    ldrb r11, [r0, r12]
    cmp r11, #0
    beq 1f
    ldr r11, [sp]
    cmp r11, #0
    beq 1f
    add r11, r11, r0
    ldrb r11, [r11, r12]
    cmp r11, #0
    beq 1f
    add r11, r11, #256
1:  bx lr
.size gba_render_blend, . - gba_render_blend

.macro FADE_PIXEL bits, n, at
    tst \bits, #(1 << (8 * \n))
    beq 9f
    ldrh r11, [r1, #2 * (\at)]
    orr r11, r11, r11, lsl #16
    and r11, r11, r5
    mla r11, r11, r6, r3
    and r11, r5, r11, lsr #4
    STORE_COLOR \at
9:
.endm

@ 第 1 対象の画素に r6 を掛け、r3 を足す。αブレンドの掛かる半透明 OBJ は除く。
@ void (top, out, end, add, mul, spread)
.global gba_render_fade
.type gba_render_fade, %function
.thumb_func
gba_render_fade:
    push {r4-r11, lr}
    mov r8, r2
    ldrd r6, r5, [sp, #36]
.balign 4
1:  ldrd r9, r10, [r0, #TAG]
    and r11, r9, r9, lsr #2
    and r12, r10, r10, lsr #2
    bic r9, r9, r11, lsr #1
    bic r10, r10, r12, lsr #1
    orr r11, r9, r10
    tst r11, #0x01010101
    bne 3f
2:  adds r0, r0, #8
    adds r1, r1, #16
    cmp r0, r8
    bne 1b
    pop {r4-r11, pc}
3:
.irp n, 0, 1, 2, 3
    FADE_PIXEL r9, \n, \n
.endr
.irp n, 0, 1, 2, 3
    FADE_PIXEL r10, \n, \n + 4
.endr
    b 2b
.size gba_render_fade, . - gba_render_fade

@ 1 辺が 32 タイル以下の回転拡縮 BG の 1 行。
@
@   r0  タイルマップ    r1  タイル          r2  書き込む先    r3  書き込む終わり
@   r4  位置。上下の半語に縦と横を 1/256 画素単位で置く       r5  1 画素ごとの差
@   r6  タイルの番号の位置のマスク        r7  それを 1 つの番号にする係数
@   r8  タイルの中の位置のマスク          r9  それを 1 つの番号にする係数
@   r10, r11  計算用
@ void (map, chars, line, end, pos, step, tile_mask, tile_scale, dot_mask, dot_scale)
.global gba_render_affine
.type gba_render_affine, %function
.thumb_func
gba_render_affine:
    push {r4-r11, lr}
    add r12, sp, #36
    ldm r12, {r4-r9}
.balign 4
1:
.rept 4
    and r10, r6, r4, ror #11
    smlad r10, r10, r7, r0
    and r11, r8, r4, ror #8
    ldrb r10, [r10]
    uadd16 r4, r4, r5
    add r10, r1, r10, lsl #6
    smlad r10, r11, r9, r10
    ldrb r10, [r10]
    strb r10, [r2], #1
.endr
    cmp r2, r3
    bne 1b
    pop {r4-r11, pc}
.size gba_render_affine, . - gba_render_affine

@ 行 r1 の 0 でない画素を、行 r0 に重ねる。r2 は r0 の終わり
@ void (line, layer, end, ones)
.global gba_render_overlay
.type gba_render_overlay, %function
.thumb_func
gba_render_overlay:
    push {r4-r8, lr}
.balign 4
1:
.rept 2
    ldrd r4, r5, [r1], #8
    ldrd r6, r7, [r0]
    usub8 r8, r4, r3
    sel r6, r4, r6
    usub8 r8, r5, r3
    sel r7, r5, r7
    strd r6, r7, [r0], #8
.endr
    cmp r0, r2
    bne 1b
    pop {r4-r8, pc}
.size gba_render_overlay, . - gba_render_overlay
