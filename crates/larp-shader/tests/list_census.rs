//! Census, not a check (ignored): per container in `LARP_CENSUS_DIR`, its view-table
//! entry reads by kind (fixed, computed, unaligned), with and without list words in
//! the user data, written to `LARP_CENSUS_OUT`.

#[test]
#[ignore]
fn census() {
    let (Some(dir), Some(out)) = (std::env::var_os("LARP_CENSUS_DIR"), std::env::var_os("LARP_CENSUS_OUT")) else {
        return;
    };
    larp_shader::emit::set_host_nvidia(true);
    larp_shader::emit::set_host_max_wave(32);
    let mut lines = String::new();
    let mut names: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    names.sort();
    for p in names {
        let bytes = std::fs::read(&p).unwrap();
        let _ = larp_shader::emit::take_list_reads();
        let r = std::panic::catch_unwind(|| larp_shader::emit::translate(&bytes));
        let [fixed, computed, unaligned] = larp_shader::emit::take_list_reads();
        let lists = match r {
            Ok(Ok(s)) => s.root_srvs.contains(&larp_shader::emit::SLOT_TABLES).to_string(),
            _ => "err".to_owned(),
        };
        lines += &format!("{}\t{fixed}\t{computed}\t{unaligned}\t{lists}\n", p.file_name().unwrap().to_string_lossy());
    }
    std::fs::write(out, lines).unwrap();
}
