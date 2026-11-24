; Fortuna MBR: находит активный раздел, читает его FAT32 BPB,
; ищет BOOTMGR в корневом каталоге, загружает первый кластер и передаёт управление.
; Ассемблируется один раз: nasm -f bin mbr.asm -o ../src/mbr.bin
; Код 16-битный real mode, без External зависимостей и без GPL-кода.

BITS 16
ORG 0x7C00

RELOC equ 0x0600 - 0x7C00

start:
    cli
    xor ax, ax
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov sp, 0x7000
    cld
    mov [drive], dl

    ; Перемещаем себя в 0x0600, чтобы освободить 0x7C00 под BOOTMGR.
    mov si, 0x7C00
    mov di, 0x0600
    mov cx, 256
    rep movsw
    jmp 0x0000:(relocated + RELOC)

relocated:
    ; Ищем активный раздел в таблице relocated MBR.
    mov si, 0x0600 + 0x01BE
.find_active:
    cmp byte [si], 0x80
    je .found_active
    add si, 16
    cmp si, 0x0600 + 0x01FE
    jb .find_active
    jmp hang
.found_active:
    mov eax, dword [si + 8]
    mov [part_lba], eax

    ; Читаем BPB раздела в 0x0800.
    mov eax, [part_lba]
    mov word [dap_off], 0x0800
    mov word [dap_cnt], 1
    call read_disk
    jc hang

    movzx eax, byte [0x0800 + 13]
    mov [spc], eax
    movzx eax, word [0x0800 + 14]
    mov [reserved], eax
    movzx eax, byte [0x0800 + 16]
    mov [nfats], eax
    mov eax, dword [0x0800 + 36]
    mov [fatsz], eax
    mov eax, dword [0x0800 + 44]
    mov [rootclus], eax

    ; root_lba = part + reserved + nfats*fatsz + (rootclus-2)*spc
    mov eax, [part_lba]
    add eax, [reserved]
    mov ebx, [nfats]
    imul ebx, [fatsz]
    add eax, ebx
    mov ebx, [rootclus]
    sub ebx, 2
    imul ebx, [spc]
    add eax, ebx
    mov [rootdir_lba], eax

    mov eax, [rootdir_lba]
    mov word [dap_off], 0x0A00
    mov word [dap_cnt], 1
    call read_disk
    jc hang

    ; Ищем short name "BOOTMGR   " среди 16 записей корня.
    mov di, 0x0A00
    mov cx, 16
.search:
    cmp byte [di], 0
    je hang
    cmp byte [di + 11], 0x0F
    je .next
    cmp byte [di + 11], 0x08
    je .next
    push di
    mov si, bootmgr_name
    mov dx, 11
.cmp_loop:
    lodsb
    cmp al, [di]
    jne .cmp_fail
    inc di
    dec dx
    jnz .cmp_loop
    pop di
    jmp .found_file
.cmp_fail:
    pop di
.next:
    add di, 32
    loop .search
    jmp hang

.found_file:
    movzx eax, word [di + 20]
    mov ebx, dword [di + 26]
    shl ebx, 16
    or eax, ebx
    mov [fileclus], eax

    ; data_lba = part + reserved + nfats*fatsz + (fileclus-2)*spc
    mov eax, [part_lba]
    add eax, [reserved]
    mov ebx, [nfats]
    imul ebx, [fatsz]
    add eax, ebx
    mov ebx, [fileclus]
    sub ebx, 2
    imul ebx, [spc]
    add eax, ebx

    mov word [dap_off], 0x7C00
    mov bx, [spc]
    mov word [dap_cnt], bx
    call read_disk
    jc hang
    jmp 0x0000:0x7C00

; eax = LBA, остальные поля DAP уже заполнены вызывающим.
read_disk:
    mov dword [dap_lba], eax
    mov dword [dap_lba + 4], 0
    mov byte [dap_size], 0x10
    mov byte [dap_res], 0
    mov word [dap_seg], 0
    mov ah, 0x42
    mov dl, [drive]
    mov si, dap
    int 0x13
    ret

hang:
    jmp $

drive      db 0
part_lba   dd 0
spc        dd 0
reserved   dd 0
nfats      dd 0
fatsz      dd 0
rootclus   dd 0
rootdir_lba dd 0
fileclus   dd 0

dap:
dap_size   db 0x10
dap_res    db 0
dap_cnt    dw 1
dap_off    dw 0x7C00
dap_seg    dw 0
dap_lba    dq 0

bootmgr_name db 'BOOTMGR    '

    times (446 - ($ - start)) db 0
    times 64 db 0
    dw 0xAA55
