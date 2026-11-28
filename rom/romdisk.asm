; romdisk.asm - PC option ROM that boots MS-DOS from a ROM disk.
;
; Copyright (c) 2026 David L Norris <dave@webaugur.com>. MIT license (see LICENSE).
;
; * 8088/8086 only (cpu 8086): runs on an IBM 5150/5160, clones, GLaBIOS, SeaBIOS.
; * POST does a far call to ROM:0003 (standard option-ROM handshake).  We take
;   1 KB from the top of conventional memory (40:13), copy tiny INT 13h/19h
;   stubs there and hook INT 19h.  Nothing else happens during POST.
; * At INT 19h (end of POST) we: let the user hold Shift to skip us, locate all
;   chunks of the ROM set (one or more EPROMs, each with its own 55 AA header
;   and checksum, anywhere in C000-F7FF on 2 KB boundaries), optionally
;   LZMA-decompress the disk image into RAM, hook INT 13h so drive 0 (A:) is the
;   ROM/RAM disk, remap the physical first floppy to B:, read the boot sector
;   and jump to it with DL=0.
; * The ROM disk looks like a 360 KB (40x2x9) diskette with no change line.
;   Raw ROM disks are read-only (write = error 03h, write protected); the
;   compressed variant lives in RAM and is writable until reset.
; * No timing loops, no port I/O, no 186+ opcodes, works from slow 8-bit ROM.
;
; Header layout (all chunks; tools/mkrom.py fills the values):
;   00 55 AA          signature
;   02 len            size / 512
;   03 entry          chunk 0: jmp init ; others: retf
;   06 "MSDOSROM"     magic
;   0E build id (4)   identical in every chunk of a set
;   12 index, 13 count
;   14 data offset (word), 16 data end (word, 0 = 64 KB)
;   18 flags: bit0 = LZMA payload
;   19 checksum fixup byte
;   1A payload size (dword), 1E image size in bytes (dword)
;   22 image size in sectors (word), 24 image KB (word)
;   26..3F reserved

        cpu     8086
        bits    16

H_MAGIC  equ 06h
H_ID     equ 0Eh
H_INDEX  equ 12h
H_COUNT  equ 13h
H_DOFF   equ 14h
H_DEND   equ 16h
H_FLAGS  equ 18h
H_PSIZE  equ 1Ah
H_ISIZE  equ 1Eh
H_ISECT  equ 22h
H_IKB    equ 24h
MAXCHUNK equ 8

        section .text start=0
rom_start:
        dw      0AA55h
        db      0               ; length, patched
        jmp     near init
        db      "MSDOSROM"
        times   40h-($-rom_start) db 0

%ifndef LOGO_TICKS
LOGO_TICKS equ 27                       ; wizard stays ~1.5 s (18.2 ticks/s); a key skips
%endif
banner  db      13,10,"MS-DOS 4.00 ROM disk (msdos-rom) - hold Shift to skip",13,10,0
msg_dragons db  13,10,"   Here be dragons!",13,10,10,"   ",0
msg_retry db    13,10,"   Press any key to retry, Esc to boot from the next device.",13,10,0
msg_chunks db   "ROM disk: a ROM chunk is missing or from another build",13,10,0
msg_mem db      "ROM disk: not enough memory to unpack",13,10,0
msg_unz db      "Decompressing...",0
msg_boot db     13,10,"Booting ROM disk as A:",13,10,0
msg_bad db      "ROM disk: boot sector read failed",13,10,0

; ---------------------------------------------------------------- POST init
init:
        push    ax
        push    bx
        push    cx
        push    si
        push    di
        push    ds
        push    es
        mov     ax, 40h
        mov     ds, ax
        dec     word [13h]              ; steal 1 KB
        mov     ax, [13h]
        mov     cl, 6
        shl     ax, cl                  ; KB -> paragraphs
        mov     es, ax
        ; copy stub template to block:0000
        push    cs
        pop     ds
        mov     si, section.stub.start
        xor     di, di
        mov     cx, stub_len
        cld
        rep     movsb
        ; fill block variables
        mov     word [es:V_romi13], int13_body
        mov     [es:V_romi13+2], cs
        mov     word [es:V_romi19], int19_body
        mov     [es:V_romi19+2], cs
        xor     ax, ax
        mov     ds, ax
        cli
        mov     ax, [19h*4]
        mov     [es:V_old19], ax
        mov     ax, [19h*4+2]
        mov     [es:V_old19+2], ax
        mov     word [19h*4], stub19
        mov     [19h*4+2], es
        sti
        pop     es
        pop     ds
        pop     di
        pop     si
        pop     cx
        pop     bx
        pop     ax
        retf

; print ASCIIZ at CS:SI
puts:
        push    ax
        push    bx
        push    si
.l:     cs lodsb
        or      al, al
        jz      .d
        mov     ah, 0Eh
        mov     bx, 7
        int     10h
        jmp     .l
.d:     pop     si
        pop     bx
        pop     ax
        ret

; ---------------------------------------------------------------- INT 19h
; entered from stub19 with DS = block
int19_body:
        cld
        sti
        push    ds
        mov     ax, 40h
        mov     ds, ax
        test    byte [17h], 03h         ; either Shift held?
        pop     ds
        jnz     .skip
%ifdef LOGO
        call    show_logo
        call    logo_wait
%endif
        mov     si, banner
        call    puts
        call    find_chunks
        jnc     .found
        mov     si, msg_chunks
.fail:  call    dragons                 ; ZF = retry
        je      int19_body
.skip:  ; give INT 19h back to the BIOS and chain
        xor     ax, ax
        mov     es, ax
        cli
        mov     ax, [V_old19]
        mov     [es:19h*4], ax
        mov     ax, [V_old19+2]
        mov     [es:19h*4+2], ax
        sti
        jmp     far [V_old19]
.found:
        mov     ax, [cs:H_ISECT]
        mov     [V_isect], ax
        mov     byte [V_mode], 0
        test    byte [cs:H_FLAGS], 1
        jz      .hook
        ; ---- compressed: need image KB + 16 KB scratch + 64 KB for DOS
        push    ds
        mov     ax, 40h
        mov     ds, ax
        mov     ax, [13h]
        mov     bx, [cs:H_IKB]
        mov     cx, bx
        add     cx, 16+64
        cmp     ax, cx
        jae     .memok
        pop     ds
        mov     si, msg_mem
        jmp     .fail
.memok: sub     ax, bx
        mov     [13h], ax
        pop     ds
        mov     cl, 6
        shl     ax, cl
        mov     [V_ramseg], ax
        mov     byte [V_mode], 1
        mov     si, msg_unz
        call    puts
        call    unpack
        mov     al, 13
        mov     ah, 0Eh
        mov     bx, 7
        int     10h
.hook:
        call    fix_equipment
        xor     ax, ax
        mov     es, ax
        cli
        mov     ax, [es:13h*4]
        mov     [V_old13], ax
        mov     ax, [es:13h*4+2]
        mov     [V_old13+2], ax
        mov     word [es:13h*4], stub13
        mov     [es:13h*4+2], ds
        sti
        mov     si, msg_boot
        call    puts
        ; read the boot sector through INT 13h (our handler) and go
.rdboot:
        mov     cx, 3
.rd:    push    cx
        xor     ax, ax
        mov     es, ax
        mov     bx, 7C00h
        mov     ax, 0201h
        mov     cx, 0001h
        xor     dx, dx
        int     13h
        pop     cx
        jnc     .go
        loop    .rd
        mov     si, msg_bad
        call    dragons
        je      .rdboot                 ; retry only the read: INT 13h is already hooked
        jmp     .skip
.go:    xor     ax, ax
        mov     ds, ax
        mov     es, ax
        xor     dx, dx
        jmp     0000h:7C00h

; Boot-fail screen: (wizard,) "Here be dragons", the message at CS:SI, and a retry
; prompt.  Returns ZF=1 to retry, ZF=0 for Esc (boot the next device).
dragons:
        push    si
%ifdef LOGO
        call    show_logo
%else
        mov     ax, 0600h               ; clear screen
        mov     bh, 07h
        xor     cx, cx
        mov     dx, 184Fh
        int     10h
        mov     ah, 02h
        xor     bx, bx
        xor     dx, dx
        int     10h
%endif
        mov     si, msg_dragons
        call    puts
        pop     si
        call    puts
        mov     si, msg_retry
        call    puts
        xor     ah, ah
        int     16h
        cmp     al, 1Bh
        je      .esc
        cmp     al, al                  ; ZF = 1
        ret
.esc:   or      al, al                  ; ZF = 0 (AL = 1Bh)
        ret

%ifdef LOGO
; Clear the screen and draw the IndianaDell wizard (RLE cells, see tools/mklogo.py) centred
; at the top of the text screen, straight into video RAM (B000 on MDA, else B800);
; leaves the cursor under it.  8088-safe, no port I/O.
show_logo:
        push    ds
        push    es
        mov     ax, 0600h
        mov     bh, 07h
        xor     cx, cx
        mov     dx, 184Fh
        int     10h
        mov     ax, 40h
        mov     ds, ax
        mov     ax, 0B800h
        cmp     byte [49h], 7
        jne     .cga
        mov     ah, 0B0h
.cga:   mov     es, ax
        push    cs
        pop     ds
        mov     si, logo_data
        mov     di, (80-LOGO_W)/2*2
        xor     dx, dx                  ; DL = column within the logo row
        cld
.run:   lodsb
        or      al, al
        jz      .done
        mov     cl, al
        shr     cl, 1
        shr     cl, 1
        shr     cl, 1                   ; CL = count
        and     al, 7
        mov     bx, logo_glyphs
        xlat                            ; AL = character
        mov     ah, [si]                ; AH = attribute
        inc     si
        xor     ch, ch
.cell:  stosw
        inc     dl
        cmp     dl, LOGO_W
        jb      .same
        xor     dl, dl
        add     di, (80-LOGO_W)*2       ; next screen row
.same:  loop    .cell
        jmp     .run
.done:  mov     ah, 02h
        xor     bx, bx
        mov     dx, LOGO_H*256
        int     10h
        pop     es
        pop     ds
        ret
logo_glyphs db  20h, 0DFh, 0DCh, 0DBh, 08h, 20h, 20h, 20h

; Keep the wizard up for LOGO_TICKS timer ticks; any key ends it early (and is eaten).
logo_wait:
        push    ds
        mov     ax, 40h
        mov     ds, ax
        mov     bx, [6Ch]
.w:     mov     ah, 01h
        int     16h
        jnz     .key
        mov     ax, [6Ch]
        sub     ax, bx
        cmp     ax, LOGO_TICKS
        jb      .w
        pop     ds
        ret
.key:   xor     ah, ah
        int     16h
        pop     ds
        ret

%include LOGO
%endif

; Equipment word: make sure BIOS/DOS see >= 1 floppy; if a physical drive 0
; exists it is remapped to B: by the INT 13h stub.
fix_equipment:
        push    ds
        mov     ax, 40h
        mov     ds, ax
        mov     ax, [10h]
        test    al, 1
        jz      .none
        ; physical drive(s) present: report 2 drives, remap phys 0 -> B:
        and     al, 03Fh
        or      al, 041h
        mov     [10h], ax
        pop     ds
        mov     byte [V_remap], 1
        ret
.none:  and     al, 03Fh
        or      al, 01h
        mov     [10h], ax
        pop     ds
        mov     byte [V_remap], 0
        ret

; Locate every chunk of this ROM set.  DS = block.  CF set on failure.
find_chunks:
        push    es
        mov     byte [V_found], 0
        mov     dx, 0C000h
.scan:  mov     es, dx
        cmp     word [es:0], 0AA55h
        jne     .next
        mov     si, H_MAGIC
        mov     cx, 12                  ; magic + build id
.cmp:   mov     al, [es:si]
        cmp     al, [cs:si]
        jne     .next
        inc     si
        loop    .cmp
        mov     bl, [es:H_INDEX]
        cmp     bl, MAXCHUNK
        jae     .next
        xor     bh, bh
        mov     al, 1
        mov     cl, bl
        shl     al, cl
        or      [V_found], al
        call    chunk_entry             ; BX -> entry
        mov     [bx+4], dx              ; chunk segment
        mov     ax, [es:H_DOFF]
        mov     [bx+6], ax
        mov     cx, [es:H_DEND]
        mov     [bx+8], cx
        sub     cx, ax                  ; bytes of data (mod 64K)
        mov     cl, 9
        push    ax
        mov     ax, [es:H_DEND]
        sub     ax, [es:H_DOFF]
        shr     ax, cl
        mov     [bx+2], ax              ; whole sectors in chunk
        pop     ax
        mov     cl, 4
        shr     ax, cl
        add     ax, dx
        mov     [bx+0], ax              ; data segment (raw chunks are 16-byte aligned)
.next:  add     dx, 80h
        cmp     dx, 0F800h
        jb      .scan
        ; all chunks 0..count-1 present?
        mov     cl, [cs:H_COUNT]
        mov     [V_nchunk], cl
        mov     al, 1
        shl     al, cl
        dec     al
        cmp     al, [V_found]
        pop     es
        jne     .bad
        clc
        ret
.bad:   stc
        ret

; BL = index -> BX = block offset of chunk table entry (10 bytes)
chunk_entry:
        push    ax
        xor     bh, bh
        mov     ax, bx
        shl     bx, 1
        shl     bx, 1
        add     bx, ax
        shl     bx, 1
        add     bx, V_chunks
        pop     ax
        ret

; ---------------------------------------------------------------- INT 13h
; Entered from stub13 for DL=0 with DS = block, caller's DS on the stack.
int13_body:
        cmp     ah, 02h
        je      i13_read
        cmp     ah, 03h
        je      i13_write
        cmp     ah, 04h
        je      .ok_al
        cmp     ah, 08h
        je      i13_params
        cmp     ah, 15h
        je      .type
        cmp     ah, 00h
        je      .ok
        cmp     ah, 01h
        je      .status
        cmp     ah, 05h
        je      .format
        cmp     ah, 16h
        je      .ok
        cmp     ah, 17h
        je      .ok
        cmp     ah, 18h
        je      .settype
        mov     ah, 01h                 ; invalid function
        jmp     i13_err
.status: xor    ax, ax
        jmp     i13_ok
.ok:    xor     ah, ah
        jmp     i13_ok
.ok_al: xor     ah, ah
        jmp     i13_ok
.type:  mov     ah, 01h                 ; diskette, no change line
        jmp     i13_ok
.format: cmp    byte [V_mode], 1
        je      .ok
        mov     ah, 03h
        jmp     i13_err
.settype: push  ax
        xor     ax, ax
        mov     es, ax
        les     di, [es:1Eh*4]
        pop     ax
        xor     ah, ah
        jmp     i13_ok

i13_params:
        xor     ax, ax
        mov     es, ax
        les     di, [es:1Eh*4]          ; diskette parameter table
        push    es
        mov     ax, 40h
        mov     es, ax
        mov     al, [es:10h]
        pop     es
        mov     dl, 1
        test    al, 1
        jz      .one
        mov     dl, al
        rol     dl, 1
        rol     dl, 1
        and     dl, 3
        inc     dl
.one:   mov     bx, 0001h               ; BL = 1: 360 KB 5.25"
        mov     cx, 2709h               ; 40 cylinders, 9 sectors
        mov     dh, 1
        xor     ax, ax
        jmp     i13_ok

i13_ok: push    ds
        push    bx
        mov     bx, 40h
        mov     ds, bx
        mov     byte [41h], 0
        pop     bx
        pop     ds
        pop     ds                      ; caller's DS (pushed by stub13)
        clc
        retf    2
i13_err: push   ds
        push    bx
        mov     bx, 40h
        mov     ds, bx
        mov     [41h], ah
        pop     bx
        pop     ds
        pop     ds
        stc
        retf    2

i13_write:
        mov     byte [V_rw], 1
        cmp     byte [V_mode], 1
        je      i13_rw
        mov     ah, 03h                 ; write protected
        jmp     i13_err
i13_read:
        mov     byte [V_rw], 0
i13_rw:
        cld
        push    bx
        push    cx
        push    dx
        push    si
        push    di
        push    bp
        push    es
        mov     bp, ds                  ; BP = block
        mov     [V_count], al
        mov     ah, 04h                 ; "sector not found" for bad CHS
        or      al, al
        jz      .err
        mov     bl, cl
        and     bl, 3Fh
        jz      .err
        cmp     bl, 9
        ja      .err
        cmp     dh, 1
        ja      .err
        test    cl, 0C0h
        jnz     .err
        cmp     ch, 39
        ja      .err
        mov     al, ch
        xor     ah, ah
        shl     ax, 1
        add     al, dh
        mov     cl, 9
        mul     cl
        dec     bl
        xor     bh, bh
        add     ax, bx
        mov     dx, ax                  ; DX = LBA
        mov     al, [V_count]
        xor     ah, ah
        mov     cx, ax                  ; CX = sectors
        add     ax, dx
        cmp     ax, 720
        mov     ah, 04h
        ja      .err
        ; caller ES:BX -> V_dseg:DI with DI < 16 (no 64 KB wrap, no DMA limits)
        mov     si, sp
        mov     bx, [ss:si+12]
        mov     di, bx
        and     di, 0Fh
        push    cx
        mov     cl, 4
        shr     bx, cl
        pop     cx
        mov     ax, es
        add     ax, bx
        mov     [V_dseg], ax
.sec:   push    cx
        push    dx
        call    get_src                 ; AX = source segment, 0 = past end
        mov     es, [V_dseg]
        cmp     byte [V_rw], 1
        je      .w
        or      ax, ax
        jz      .zero
        mov     ds, ax
        xor     si, si
        mov     cx, 256
        push    di
        rep     movsw
        pop     di
        jmp     .nx
.zero:  mov     cx, 256
        push    di
        rep     stosw                   ; AX = 0
        pop     di
        jmp     .nx
.w:     or      ax, ax
        jz      .wp
        push    di
        mov     si, di
        mov     bx, es
        mov     ds, bx
        mov     es, ax
        xor     di, di
        mov     cx, 256
        rep     movsw
        pop     di
.nx:    mov     ds, bp
        add     word [V_dseg], 32
        pop     dx
        inc     dx
        pop     cx
        loop    .sec
        pop     es
        pop     bp
        pop     di
        pop     si
        pop     dx
        pop     cx
        pop     bx
        mov     al, [V_count]
        xor     ah, ah
        jmp     i13_ok
.wp:    pop     dx
        pop     cx
        mov     ds, bp
        mov     ah, 03h
.err:   pop     es
        pop     bp
        pop     di
        pop     si
        pop     dx
        pop     cx
        pop     bx
        jmp     i13_err

; DX = LBA, DS = block -> AX = paragraph of that 512-byte sector, 0 if none.
; Clobbers BX, CX, DX.
get_src:
        cmp     byte [V_mode], 1
        jne     .raw
        cmp     dx, [V_isect]
        jae     .none
        mov     ax, dx
        mov     cl, 5
        shl     ax, cl
        add     ax, [V_ramseg]
        ret
.raw:   mov     bx, V_chunks
        mov     cl, [V_nchunk]
        xor     ch, ch
.l:     cmp     dx, [bx+2]
        jb      .f
        sub     dx, [bx+2]
        add     bx, 10
        loop    .l
.none:  xor     ax, ax
        ret
.f:     mov     ax, dx
        mov     cl, 5
        shl     ax, cl
        add     ax, [bx]
        ret

; ---------------------------------------------------------------- LZMA
; Decompress the LZMA (lc=3 lp=0 pb=0, raw stream) payload into V_ramseg:0.
; Uses a 16 KB scratch segment just below the image for probabilities,
; variables and the stack.  DS = block on entry and exit.
NPROBS   equ 7151
P_ISMATCH equ 0*2
P_ISREP  equ 12*2
P_ISREPG0 equ 24*2
P_ISREPG1 equ 36*2
P_ISREPG2 equ 48*2
P_ISREP0L equ 60*2
P_POSSLOT equ 72*2
P_SPECPOS equ 328*2
P_ALIGN  equ 443*2
P_LENM   equ 459*2
P_LENR   equ 733*2
P_LIT    equ 1007*2
Z_range  equ 3800h
Z_code   equ 3804h
Z_rep0   equ 3808h
Z_rep1   equ 380Ch
Z_rep2   equ 3810h
Z_rep3   equ 3814h
Z_left   equ 3818h
Z_tmp    equ 381Ch
Z_inend  equ 3820h
Z_blk    equ 3822h
Z_m      equ 3824h
Z_sym    equ 3826h
Z_slot   equ 3828h
Z_state  equ 382Ah
Z_prev   equ 382Bh
Z_cidx   equ 382Ch
Z_mb     equ 382Dh
Z_mbit   equ 382Eh

unpack:
        push    es
        mov     [V_oldss], ss
        mov     [V_oldsp], sp
        mov     bx, ds
        mov     ax, [V_ramseg]
        sub     ax, 400h
        cli
        mov     ss, ax
        mov     sp, 4000h
        sti
        mov     [ss:Z_blk], bx
        ; probabilities = 1024
        mov     es, ax
        xor     di, di
        mov     cx, NPROBS
        mov     ax, 400h
        cld
        rep     stosw
        mov     ax, [cs:H_ISIZE]
        mov     [ss:Z_left], ax
        mov     ax, [cs:H_ISIZE+2]
        mov     [ss:Z_left+2], ax
        mov     ax, [cs:H_DEND]
        mov     [ss:Z_inend], ax
        mov     byte [ss:Z_cidx], 0
        mov     si, [cs:H_DOFF]
        push    cs
        pop     ds
        mov     es, [ss:Z_blk]
        mov     es, [es:V_ramseg]
        xor     di, di
        call    lzma
        mov     ds, [ss:Z_blk]
        cli
        mov     ss, [V_oldss]
        mov     sp, [V_oldsp]
        sti
        pop     es
        ret

getbyte:                                ; AL = next input byte
        cmp     si, [ss:Z_inend]
        jne     .g
        call    next_chunk
.g:     lodsb
        ret

next_chunk:
        push    bx
        push    es
        mov     es, [ss:Z_blk]
        mov     bl, [ss:Z_cidx]
        inc     bl
        mov     [ss:Z_cidx], bl
        xor     bh, bh
        mov     ax, bx
        shl     bx, 1
        shl     bx, 1
        add     bx, ax
        shl     bx, 1
        add     bx, V_chunks
        mov     ds, [es:bx+4]
        mov     si, [es:bx+6]
        mov     ax, [es:bx+8]
        mov     [ss:Z_inend], ax
        pop     es
        pop     bx
        ret

rc_norm:                                ; clobbers AX, DX
        cmp     byte [ss:Z_range+3], 0
        jne     .r
        mov     ax, [ss:Z_range]
        mov     dx, [ss:Z_range+2]
        mov     dh, dl
        mov     dl, ah
        mov     ah, al
        xor     al, al
        mov     [ss:Z_range], ax
        mov     [ss:Z_range+2], dx
        call    getbyte
        mov     dx, [ss:Z_code+2]
        mov     dh, dl
        mov     ah, [ss:Z_code+1]
        mov     dl, ah
        mov     ah, [ss:Z_code]
        mov     [ss:Z_code], ax
        mov     [ss:Z_code+2], dx
.r:     ret

rc_bit:                                 ; BX = prob offset -> CF = bit; clobbers AX, DX
        push    cx
        push    bp
        mov     ax, [ss:Z_range]
        mov     dx, [ss:Z_range+2]
        mov     al, ah
        mov     ah, dl
        mov     dl, dh
        xor     dh, dh
        shr     dx, 1
        rcr     ax, 1
        shr     dx, 1
        rcr     ax, 1
        shr     dx, 1
        rcr     ax, 1                   ; DX:AX = range >> 11
        mov     cx, [ss:bx]
        mov     bp, dx
        mul     cx
        push    dx
        push    ax
        mov     ax, bp
        mul     cx
        pop     bp
        pop     dx
        add     dx, ax                  ; DX:BP = bound
        mov     ax, [ss:Z_code+2]
        cmp     ax, dx
        jne     .c
        mov     ax, [ss:Z_code]
        cmp     ax, bp
.c:     jae     .one
        mov     [ss:Z_range], bp
        mov     [ss:Z_range+2], dx
        mov     ax, 2048
        sub     ax, cx
        mov     cl, 5
        shr     ax, cl
        add     [ss:bx], ax
        call    rc_norm
        clc
        jmp     .d
.one:   sub     [ss:Z_range], bp
        sbb     [ss:Z_range+2], dx
        sub     [ss:Z_code], bp
        sbb     [ss:Z_code+2], dx
        mov     ax, cx
        mov     cl, 5
        shr     ax, cl
        sub     [ss:bx], ax
        call    rc_norm
        stc
.d:     pop     bp
        pop     cx
        ret

bittree:                                ; BP = base, CL = bits -> AX
        push    bx
        push    cx
        mov     word [ss:Z_m], 1
        mov     ch, cl
.l:     mov     bx, [ss:Z_m]
        shl     bx, 1
        add     bx, bp
        call    rc_bit
        rcl     word [ss:Z_m], 1
        dec     ch
        jnz     .l
        pop     cx
        mov     dx, 1
        shl     dx, cl
        mov     ax, [ss:Z_m]
        sub     ax, dx
        pop     bx
        ret

rbittree:                               ; BP = base, CL = bits -> AX (reverse)
        push    bx
        push    cx
        mov     word [ss:Z_m], 1
        mov     word [ss:Z_sym], 0
        mov     ch, cl
        xor     cl, cl
.l:     mov     bx, [ss:Z_m]
        shl     bx, 1
        add     bx, bp
        call    rc_bit
        rcl     word [ss:Z_m], 1
        mov     ax, [ss:Z_m]
        and     ax, 1
        shl     ax, cl
        or      [ss:Z_sym], ax
        inc     cl
        dec     ch
        jnz     .l
        mov     ax, [ss:Z_sym]
        pop     cx
        pop     bx
        ret

lendec:                                 ; BP = length coder base -> AX = len-2
        mov     bx, bp
        call    rc_bit
        jc      .c1
        add     bp, 4
        mov     cl, 3
        call    bittree
        ret
.c1:    lea     bx, [bp+2]
        call    rc_bit
        jc      .c2
        add     bp, 20
        mov     cl, 3
        call    bittree
        add     ax, 8
        ret
.c2:    add     bp, 36
        mov     cl, 8
        call    bittree
        add     ax, 16
        ret

; DX:AX = distance back (>= 1) -> DX = segment, AX = offset (relative to ES:DI)
srcptr:
        push    cx
        mov     cx, ax
        and     cx, 15
        shr     dx, 1
        rcr     ax, 1
        shr     dx, 1
        rcr     ax, 1
        shr     dx, 1
        rcr     ax, 1
        shr     dx, 1
        rcr     ax, 1
        mov     dx, es
        sub     dx, ax
        mov     ax, di
        sub     ax, cx
        jnc     .ok
        add     ax, 16
        dec     dx
.ok:    pop     cx
        ret

rep0p1:                                 ; DX:AX = rep0 + 1
        mov     ax, [ss:Z_rep0]
        mov     dx, [ss:Z_rep0+2]
        add     ax, 1
        adc     dx, 0
        ret

lzma:
        cld
        xor     ax, ax
        mov     [ss:Z_state], al
        mov     [ss:Z_prev], al
        mov     bx, Z_rep0
.zr:    mov     [ss:bx], ax
        add     bx, 2
        cmp     bx, Z_rep3+4
        jb      .zr
        mov     word [ss:Z_range], 0FFFFh
        mov     word [ss:Z_range+2], 0FFFFh
        call    getbyte                 ; always 0
        mov     cx, 4
.ci:    call    getbyte
        mov     dx, [ss:Z_code+2]
        mov     dh, dl
        mov     ah, [ss:Z_code+1]
        mov     dl, ah
        mov     ah, [ss:Z_code]
        mov     [ss:Z_code], ax
        mov     [ss:Z_code+2], dx
        loop    .ci
.loop:  mov     ax, [ss:Z_left]
        or      ax, [ss:Z_left+2]
        jnz     .more
        ret
.more:  cmp     di, 8000h               ; keep DI < 8000h so copies never wrap
        jb      .dn
        sub     di, 8000h
        mov     ax, es
        add     ax, 800h
        mov     es, ax
.dn:    mov     bl, [ss:Z_state]
        xor     bh, bh
        shl     bx, 1
        push    bx                      ; BX = state*2 (word index)
        add     bx, P_ISMATCH
        call    rc_bit
        jc      .match
        pop     bx
        call    literal
        mov     al, [ss:Z_state]
        cmp     al, 4
        jb      .s0
        cmp     al, 10
        jb      .s3
        sub     al, 3
.s3:    sub     al, 3
        jmp     .ss
.s0:    xor     al, al
.ss:    mov     [ss:Z_state], al
        jmp     .loop
.match: pop     bx
        push    bx
        add     bx, P_ISREP
        call    rc_bit
        jc      .rep
        ; plain match
        call    shift_reps
        mov     bp, P_LENM
        call    lendec
        push    ax
        mov     al, 7
        call    st_upd
        pop     ax
        pop     bx
        push    ax
        call    decode_dist
        pop     cx
        add     cx, 2
        jmp     .copy
.rep:   pop     bx
        push    bx
        add     bx, P_ISREPG0
        call    rc_bit
        jc      .g0
        pop     bx
        push    bx
        add     bx, P_ISREP0L
        call    rc_bit
        jc      .long
        pop     bx
        mov     al, 9                   ; short rep: one byte at rep0
        call    st_upd
        mov     cx, 1
        jmp     .copy
.g0:    pop     bx
        push    bx
        add     bx, P_ISREPG1
        call    rc_bit
        jc      .g1
        mov     ax, [ss:Z_rep1]
        mov     dx, [ss:Z_rep1+2]
        jmp     .sw1
.g1:    pop     bx
        push    bx
        add     bx, P_ISREPG2
        call    rc_bit
        jc      .g2
        mov     ax, [ss:Z_rep2]
        mov     dx, [ss:Z_rep2+2]
        jmp     .sw2
.g2:    mov     ax, [ss:Z_rep3]
        mov     dx, [ss:Z_rep3+2]
        mov     cx, [ss:Z_rep2]
        mov     [ss:Z_rep3], cx
        mov     cx, [ss:Z_rep2+2]
        mov     [ss:Z_rep3+2], cx
.sw2:   mov     cx, [ss:Z_rep1]
        mov     [ss:Z_rep2], cx
        mov     cx, [ss:Z_rep1+2]
        mov     [ss:Z_rep2+2], cx
.sw1:   mov     cx, [ss:Z_rep0]
        mov     [ss:Z_rep1], cx
        mov     cx, [ss:Z_rep0+2]
        mov     [ss:Z_rep1+2], cx
        mov     [ss:Z_rep0], ax
        mov     [ss:Z_rep0+2], dx
.long:  pop     bx
        mov     bp, P_LENR
        call    lendec
        push    ax
        mov     al, 8
        call    st_upd
        pop     cx
        add     cx, 2
.copy:  ; copy CX bytes from distance rep0+1, clamped to what is left
        mov     ax, [ss:Z_left+2]
        or      ax, ax
        jnz     .cl
        cmp     cx, [ss:Z_left]
        jbe     .cl
        mov     cx, [ss:Z_left]
.cl:    sub     [ss:Z_left], cx
        sbb     word [ss:Z_left+2], 0
        call    rep0p1
        call    srcptr
        push    ds
        push    si
        mov     ds, dx
        mov     si, ax
        rep     movsb
        pop     si
        pop     ds
        mov     al, [es:di-1]
        mov     [ss:Z_prev], al
        jmp     .loop

st_upd:                                 ; AL = new state if state < 7, else AL+3
        cmp     byte [ss:Z_state], 7
        jb      .s
        add     al, 3
.s:     mov     [ss:Z_state], al
        ret

shift_reps:
        mov     bx, Z_rep2
.l:     mov     ax, [ss:bx]
        mov     [ss:bx+4], ax
        mov     ax, [ss:bx+2]
        mov     [ss:bx+6], ax
        sub     bx, 4
        cmp     bx, Z_rep0
        jae     .l
        ret

literal:
        mov     al, [ss:Z_prev]
        mov     cl, 5
        shr     al, cl
        xor     ah, ah
        mov     dx, 600h
        mul     dx
        add     ax, P_LIT
        mov     bp, ax
        mov     word [ss:Z_m], 1
        cmp     byte [ss:Z_state], 7
        jb      .plain
        call    rep0p1
        call    srcptr
        push    ds
        mov     ds, dx
        mov     bx, ax
        mov     al, [bx]
        pop     ds
        mov     [ss:Z_mb], al
.ml:    mov     al, [ss:Z_mb]
        rol     al, 1
        and     al, 1
        mov     [ss:Z_mbit], al
        shl     byte [ss:Z_mb], 1
        inc     al
        mov     ah, al
        xor     al, al
        add     ax, [ss:Z_m]
        shl     ax, 1
        add     ax, bp
        mov     bx, ax
        call    rc_bit
        rcl     word [ss:Z_m], 1
        mov     al, [ss:Z_m]
        and     al, 1
        cmp     al, [ss:Z_mbit]
        jne     .plain
        cmp     word [ss:Z_m], 100h
        jb      .ml
        jmp     .out
.plain: cmp     word [ss:Z_m], 100h
        jae     .out
        mov     bx, [ss:Z_m]
        shl     bx, 1
        add     bx, bp
        call    rc_bit
        rcl     word [ss:Z_m], 1
        jmp     .plain
.out:   mov     al, [ss:Z_m]
        stosb
        mov     [ss:Z_prev], al
        sub     word [ss:Z_left], 1
        sbb     word [ss:Z_left+2], 0
        ret

decode_dist:                            ; AX = len-2 -> rep0
        cmp     ax, 3
        jbe     .k
        mov     ax, 3
.k:     mov     cl, 7
        shl     ax, cl
        add     ax, P_POSSLOT
        mov     bp, ax
        mov     cl, 6
        call    bittree
        cmp     ax, 4
        jae     .big
        mov     [ss:Z_rep0], ax
        mov     word [ss:Z_rep0+2], 0
        ret
.big:   mov     [ss:Z_slot], ax
        mov     cx, ax
        shr     cx, 1
        dec     cx                      ; CL = direct bits
        and     ax, 1
        or      ax, 2
        xor     dx, dx
        push    cx
.sh:    shl     ax, 1
        rcl     dx, 1
        loop    .sh
        pop     cx
        mov     [ss:Z_rep0], ax
        mov     [ss:Z_rep0+2], dx
        cmp     word [ss:Z_slot], 14
        jae     .direct
        sub     ax, [ss:Z_slot]
        shl     ax, 1
        add     ax, P_SPECPOS
        mov     bp, ax
        call    rbittree
        add     [ss:Z_rep0], ax
        adc     word [ss:Z_rep0+2], 0
        ret
.direct:
        sub     cl, 4
        mov     word [ss:Z_tmp], 0
        mov     word [ss:Z_tmp+2], 0
.dl:    shr     word [ss:Z_range+2], 1
        rcr     word [ss:Z_range], 1
        mov     ax, [ss:Z_code+2]
        cmp     ax, [ss:Z_range+2]
        jne     .x
        mov     ax, [ss:Z_code]
        cmp     ax, [ss:Z_range]
.x:     jb      .zero
        mov     ax, [ss:Z_range]
        sub     [ss:Z_code], ax
        mov     ax, [ss:Z_range+2]
        sbb     [ss:Z_code+2], ax
        stc
        jmp     .sb
.zero:  clc
.sb:    rcl     word [ss:Z_tmp], 1
        rcl     word [ss:Z_tmp+2], 1
        call    rc_norm
        dec     cl
        jnz     .dl
        mov     ax, [ss:Z_tmp]
        mov     dx, [ss:Z_tmp+2]
        mov     cx, 4
.s4:    shl     ax, 1
        rcl     dx, 1
        loop    .s4
        add     [ss:Z_rep0], ax
        adc     [ss:Z_rep0+2], dx
        mov     bp, P_ALIGN
        mov     cl, 4
        call    rbittree
        add     [ss:Z_rep0], ax
        adc     word [ss:Z_rep0+2], 0
        ret

code_end:

; ---------------------------------------------------------------- RAM stub
; Copied to the 1 KB block at the top of memory; CS = block when it runs.
        section stub follows=.text vstart=0
stub13:
        cmp     dl, 0
        je      .mine
        cmp     dl, 1
        jne     .old
        cmp     byte [cs:V_remap], 1
        je      .remap
.old:   jmp     far [cs:V_old13]
.mine:  push    ds
        push    cs
        pop     ds
        jmp     far [cs:V_romi13]
.remap: mov     [cs:V_sav], ah          ; physical drive 0 appears as B:
        mov     dl, 0
        pushf
        call    far [cs:V_old13]
        pushf
        cmp     byte [cs:V_sav], 08h
        je      .k
        mov     dl, 1
.k:     popf
        retf    2
stub19: push    cs
        pop     ds
        jmp     far [cs:V_romi19]
        align   2
V_old13  dd 0
V_old19  dd 0
V_romi13 dd 0
V_romi19 dd 0
V_ramseg dw 0
V_isect  dw 0
V_dseg   dw 0
V_oldss  dw 0
V_oldsp  dw 0
V_sav    db 0
V_remap  db 0
V_mode   db 0
V_nchunk db 0
V_found  db 0
V_rw     db 0
V_count  db 0
        align   2
V_chunks times MAXCHUNK*10 db 0
stub_len equ $-stub13
