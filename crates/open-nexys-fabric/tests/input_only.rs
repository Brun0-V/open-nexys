use open_nexys_fabric::Fabric;

#[test]
fn nexys2_input_only_pins() {
    let fabric = Fabric::load().unwrap();
    let s500 = fabric.input_only_pins("xc3s500e", "fg320").unwrap();
    let s1200 = fabric.input_only_pins("xc3s1200e", "fg320").unwrap();
    // Slide switch SW0 is on an input-only ball on both dies.
    assert!(s500.contains("G18") && s1200.contains("G18"));
    // The 500K board's LD4-LD7 pins: full IOs on the XC3S500E, input-only on the XC3S1200E.
    for pin in ["E17", "P15", "F4", "R4"] {
        assert!(!s500.contains(pin), "{pin} on 500e");
        assert!(s1200.contains(pin), "{pin} on 1200e");
    }
    // LD0 can drive; the 50 MHz clock ball B8 is an input-only global-clock pin.
    assert!(!s500.contains("J14"));
    assert!(s500.contains("B8"));
}
