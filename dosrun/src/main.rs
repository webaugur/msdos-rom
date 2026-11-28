use x86_realmode::bios::{load_option_rom, BasicHost, Bios, BiosConfig, ImageDisk};
use x86_realmode::{CpuModel, FlatMemory, Machine, NullIo};
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut m = Machine::new(CpuModel::I8086, FlatMemory::new(), NullIo);
    let mut host = BasicHost::new();
    let mut cfg = BiosConfig::default();
    if a[1] == "rom" {
        cfg.floppies = 0;
        for (i, f) in a[2..].iter().enumerate() { let len = std::fs::read(f).unwrap().len() as u16; let r = load_option_rom(&mut m, &std::fs::read(f).unwrap(), Some(0xC800 + i as u16 * (len / 16))); println!("{:?}", r.map(|x| format!("{:?}", x))); }
    } else {
        host.attach_disk(0, ImageDisk::from_file(&a[1]).unwrap());
    }
    host.type_str("VER\r");
    let mut bios = Bios::new(host, cfg);
    let stop = bios.boot_hle(&mut m, 300_000_000);
    println!("stop={:?} cs:ip={:04x}:{:04x} instr={}", stop, m.cpu.cs(), m.cpu.ip, m.instructions);
    println!("{:?}", bios.option_roms);
    print!("{}", String::from_utf8_lossy(&bios.host.console));
}
