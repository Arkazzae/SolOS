use super::*;

fn send(rtc: &mut Rtc, data: &[u8]) {
    rtc.write(0x4840, 0, rtc.now);
    rtc.write(0x4840, 1, rtc.now);
    for &d in data {
        rtc.write(0x4841, d, rtc.now);
        rtc.sync(rtc.now + 82);
    }
}

#[test]
fn pal_and_ntsc_accumulate_fractional_seconds_across_frames() {
    for pal in [false, true] {
        let mut rtc = Rtc::new(false, pal);
        for n in 1..=60 {
            rtc.sync(n * (rtc.hz - 1) / 60);
        }
        assert_eq!(rtc.time(), 0);
        rtc.sync(rtc.hz);
        assert_eq!(rtc.time(), 1);
        rtc.sync(86400 * rtc.hz);
        assert_eq!(rtc.time(), 0);
        assert_eq!(rtc.digits[12], 0);
        assert_eq!(civil(rtc.date()), (2000, 1, 2));
    }
}

#[test]
fn only_the_two_digit_calendar_repeats_a_leap_day_in_2100() {
    for epson in [false, true] {
        let mut rtc = Rtc::new(epson, false);
        rtc.put_date(days(2099, 12, 31));
        rtc.pass_time(60 * 86400);
        let date = if epson { (2000, 2, 29) } else { (2100, 3, 1) };
        assert_eq!(civil(rtc.date()), date);
        let mut stepped = rtc.clone();
        rtc.pass_time(36525 * 86400);
        for _ in 0..36525 {
            stepped.pass_time(86400);
        }
        assert_eq!(rtc.digits, stepped.digits);
    }
}

#[test]
fn epson_serial_busy_wrap_and_carry_during_read() {
    let mut rtc = Rtc::new(true, false);
    send(&mut rtc, &[3, 15, 4, 8, 5]);
    assert_eq!(rtc.time(), 58);
    send(&mut rtc, &[12, 15]);
    assert_eq!(rtc.read(0x4841, rtc.now), Some(4));
    let now = rtc.now;
    assert_eq!(rtc.read(0x4841, now + 81), Some(0));
    assert_eq!(rtc.read(0x4841, now + 82), Some(8));
    rtc.sync(rtc.hz);
    for d in [5, 0, 8, 0, 8] {
        assert_eq!(rtc.read(0x4841, rtc.now + 82), Some(d));
    }
    send(&mut rtc, &[12, 3]);
    assert_eq!(rtc.read(0x4841, rtc.now), Some(0));
}

#[test]
fn epson_noon_midnight_and_calendar_ram() {
    let mut rtc = Rtc::new(true, false);
    send(&mut rtc, &[3, 15, 0]);
    rtc.put_time(43199);
    rtc.pass_time(1);
    assert_eq!(&rtc.digits[4..6], &[2, 5]); // 12 pm
    send(&mut rtc, &[3, 13, 0]);
    let ram = [15, 14, 13, 12, 11, 10];
    send(&mut rtc, &[3, 6, 15, 14, 13, 12, 11, 10]);
    rtc.pass_time(43200);
    assert_eq!(&rtc.digits[4..6], &[2, 1]); // 12 am
    assert_eq!(rtc.time(), 0);
    assert_eq!(rtc.digits[6..12], ram);
    assert_eq!(rtc.digits[12], 0);
}

#[test]
fn epson_hold_keeps_one_tick_stop_keeps_none_and_reset_clears_on_deselect() {
    let mut rtc = Rtc::new(true, false);
    send(&mut rtc, &[3, 13, 3]);
    rtc.sync(5 * rtc.hz);
    assert_eq!(rtc.time(), 0);
    send(&mut rtc, &[3, 13, 2]);
    assert_eq!(rtc.time(), 1);
    send(&mut rtc, &[3, 15, 6]);
    rtc.sync(8 * rtc.hz);
    rtc.pass_time(3600);
    assert_eq!(rtc.time(), 1);
    send(&mut rtc, &[3, 15, 5]);
    assert_eq!(rtc.time(), 0);
    rtc.write(0x4840, 0, rtc.now);
    rtc.sync(rtc.now + rtc.hz);
    assert_eq!(rtc.time(), 1);
}

#[test]
fn epson_adjust_rounds_up_at_thirty_and_signals_busy_for_125us() {
    for sec in [29, 30] {
        let mut rtc = Rtc::new(true, false);
        rtc.put_time(86340 + sec);
        send(&mut rtc, &[3, 13, 10]);
        send(&mut rtc, &[12, 13]);
        assert_eq!(rtc.peek(0x4841), Some(10));
        rtc.sync(rtc.now + rtc.hz.div_ceil(8000));
        assert_eq!(rtc.peek(0x4841), Some(2));
        assert_eq!(rtc.time(), if sec == 29 { 86340 } else { 0 });
        assert_eq!(rtc.digits[6], if sec == 29 { 1 } else { 2 });
    }
}

#[test]
fn epson_periodic_flag_is_masked_pulsed_or_acknowledged_on_read() {
    for (rate, divisor, seconds) in [(0, 64, 1), (4, 1, 1), (8, 1, 60), (12, 1, 3600)] {
        for mode in [0, 1, 2] {
            let mut rtc = Rtc::new(true, false);
            send(&mut rtc, &[3, 14, rate | mode]);
            send(&mut rtc, &[12, 13]);
            let boundary = (seconds * rtc.hz).div_ceil(divisor);
            rtc.sync(boundary - 1);
            assert_eq!(rtc.peek(0x4841), Some(2));
            rtc.sync(boundary);
            assert_eq!(rtc.peek(0x4841), Some(if mode == 1 { 2 } else { 6 }));
            rtc.sync(boundary + rtc.hz.div_ceil(128));
            assert_eq!(
                rtc.read(0x4841, rtc.now),
                Some(if mode == 2 { 6 } else { 2 })
            );
            assert_eq!(rtc.digits[13], 2);
        }
    }
}

#[test]
fn battery_rejects_mismatched_clocks_and_keeps_subseconds_across_time_changes() {
    let mut rtc = Rtc::new(true, false);
    rtc.sync(rtc.hz - 1);
    let mut data = vec![];
    rtc.save_battery(&mut data, 500);
    assert!(!Rtc::new(false, false).load_battery(&data, 501, 0));
    assert!(rtc.load_battery(&data, 400, 1000));
    rtc.sync(1001);
    assert_eq!(rtc.time(), 1);
    data[20..24].fill(255);
    assert!(!rtc.load_battery(&data, 501, 0));
    assert_eq!(rtc.time(), 1);
    let mut sharp = Rtc::new(false, false);
    sharp.mode = WRITE;
    sharp.index = 12;
    assert!(!sharp.valid_state());
}
