# msdos-rom: MS-DOS 4.00 from Microsoft's MIT source -> floppy images, PC option ROMs and the
# `msdos` Linux command. `make` needs python3, nasm and cargo; `make dos` also needs dosbox-x.
PREFIX   ?= /usr/local
BINDIR   ?= $(PREFIX)/bin
DATADIR  ?= $(PREFIX)/share/msdos
CARGO    ?= cargo
PY       ?= python3
B        := work/bin
OUT      := out
IMG      := images
CORE     := +$(B)/IO.SYS +$(B)/MSDOS.SYS $(B)/COMMAND.COM
# dosrun image: everything from the build except the code-page/SELECT installer files
UTILS     = $(filter-out $(B)/IO.SYS $(B)/MSDOS.SYS $(B)/COMMAND.COM $(B)/MSBOOT.BIN $(B)/SELECT.% $(B)/%.CPI,$(wildcard $(B)/*))
MSDOS    := dosrun/target/release/msdos

.PHONY: all dos images roms msdos test test-rom install uninstall bench clean distclean logo

all: images msdos

# 1. MS-DOS 4.00 itself (about a minute under headless DOSBox-X)
dos: $(B)/IO.SYS
$(B)/IO.SYS:
	./build.sh

# 2. disk images
$(IMG)/msdos.img: $(B)/IO.SYS files/dosrun/CONFIG.SYS tools/mkfat12.py
	@mkdir -p $(IMG)
	$(PY) tools/mkfat12.py --boot $(B)/MSBOOT.BIN --geometry 1440 --label MSDOS4 -o $@ $(CORE) files/dosrun/CONFIG.SYS $(UTILS)
$(IMG)/msdos-360k.img: $(B)/IO.SYS files/CONFIG.SYS files/AUTOEXEC.BAT tools/mkfat12.py
	@mkdir -p $(IMG)
	$(PY) tools/mkfat12.py --boot $(B)/MSBOOT.BIN --geometry 360 -o $@ $(CORE) files/CONFIG.SYS files/AUTOEXEC.BAT \
	    $(B)/FORMAT.COM $(B)/SYS.COM $(B)/FDISK.EXE $(B)/CHKDSK.COM $(B)/MEM.EXE $(B)/DEBUG.COM $(B)/EDLIN.COM $(B)/MODE.COM $(B)/XCOPY.EXE
$(OUT)/romdisk.img: $(B)/IO.SYS files/CONFIG.SYS files/AUTOEXEC.BAT tools/mkfat12.py
	@mkdir -p $(OUT)
	$(PY) tools/mkfat12.py --boot $(B)/MSBOOT.BIN --romdisk-free-kb 0 --label MSDOSROM -o $@ $(CORE) files/CONFIG.SYS files/AUTOEXEC.BAT

# 3. option ROMs (code is position independent: any 2 KB boundary C000-F7FF, so the card's
#    address jumper picks C800/D000/E000 without rebuilding)
# LZMA variants have ~200 bytes to spare: text banner + text "Here be dragons" screen.
# Raw variants have KBs to spare: they also show the IndianaDell wizard (rom/logo-rom.inc).
$(OUT)/romdisk.bin: rom/romdisk.asm
	@mkdir -p $(OUT)
	nasm -f bin -o $@ rom/romdisk.asm
$(OUT)/romdisk-logo.bin: rom/romdisk.asm rom/logo-rom.inc
	@mkdir -p $(OUT)
	nasm -f bin -DLOGO='"rom/logo-rom.inc"' -o $@ rom/romdisk.asm
$(IMG)/rom64z.bin: $(OUT)/romdisk.bin $(OUT)/romdisk.img tools/mkrom.py
	$(PY) tools/mkrom.py --code $(OUT)/romdisk.bin --image $(OUT)/romdisk.img --chunk 65536 --lzma -o $(IMG)/rom64z
$(IMG)/rom2x32z-0.bin: $(OUT)/romdisk.bin $(OUT)/romdisk.img tools/mkrom.py
	$(PY) tools/mkrom.py --code $(OUT)/romdisk.bin --image $(OUT)/romdisk.img --chunk 32768 --lzma -o $(IMG)/rom2x32z
$(IMG)/rom2x64-0.bin: $(OUT)/romdisk-logo.bin $(OUT)/romdisk.img tools/mkrom.py
	$(PY) tools/mkrom.py --code $(OUT)/romdisk-logo.bin --image $(OUT)/romdisk.img --chunk 65536 -o $(IMG)/rom2x64
$(IMG)/rom4x32-0.bin: $(OUT)/romdisk-logo.bin $(OUT)/romdisk.img tools/mkrom.py
	$(PY) tools/mkrom.py --code $(OUT)/romdisk-logo.bin --image $(OUT)/romdisk.img --chunk 32768 -o $(IMG)/rom4x32

roms: $(IMG)/rom64z.bin $(IMG)/rom2x32z-0.bin $(IMG)/rom2x64-0.bin $(IMG)/rom4x32-0.bin
images: $(IMG)/msdos.img $(IMG)/msdos-360k.img roms
	@cd $(IMG) && sha256sum *.img *.bin > SHA256SUMS && ls -l

# 4. the msdos command
msdos: $(MSDOS)
$(MSDOS): dosrun/Cargo.toml $(wildcard dosrun/src/*.rs) dosrun/src/logo.txt
	cd dosrun && $(CARGO) build --release

logo: tools/mklogo.py
	$(PY) tools/mklogo.py --all

test: msdos $(IMG)/msdos.img
	cd dosrun && $(CARGO) test --release
	$(PY) test/session.py $(MSDOS) $(IMG)/msdos.img
	$(PY) test/pty_login.py $(MSDOS) $(IMG)/msdos.img
test-rom: $(IMG)/rom64z.bin $(IMG)/msdos-360k.img
	$(PY) test/qemu_screen.py --wait 10 --type VER --expect 'Version 4.00' -- -cpu 486 -m 1 -net none -option-rom $(IMG)/rom64z.bin
	$(PY) test/qemu_screen.py --wait 10 --type VER --expect 'Version 4.00' -- -cpu 486 -m 1 -net none -fda $(IMG)/msdos-360k.img

bench: msdos $(IMG)/msdos.img
	bench/msdos-bench

install: msdos $(IMG)/msdos.img
	install -d $(DESTDIR)$(BINDIR) $(DESTDIR)$(DATADIR)
	install -m 755 $(MSDOS) $(DESTDIR)$(BINDIR)/msdos
	install -m 755 bench/msdos-bench $(DESTDIR)$(BINDIR)/msdos-bench
	install -m 644 $(IMG)/msdos.img $(DESTDIR)$(DATADIR)/msdos.img
	install -m 644 LICENSE.MS-DOS $(DESTDIR)$(DATADIR)/LICENSE.MS-DOS
	@echo "installed $(BINDIR)/msdos; to use it as a login shell see README.md (/etc/shells, chsh)"
uninstall:
	rm -f $(DESTDIR)$(BINDIR)/msdos $(DESTDIR)$(BINDIR)/msdos-bench $(DESTDIR)$(DATADIR)/msdos.img $(DESTDIR)$(DATADIR)/LICENSE.MS-DOS
	-rmdir $(DESTDIR)$(DATADIR)

clean:
	rm -rf $(OUT)
	-cd dosrun && $(CARGO) clean
distclean: clean
	rm -rf work
