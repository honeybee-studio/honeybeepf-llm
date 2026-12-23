//! A process's memory map as the library discovery reads it.
#![no_main]

use honeybeepf_llm::probes::maps;
use honeybeepf_llm_fuzz::grow;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    for mapping in maps::fuzz_read(&grow(data)) {
        let _ = (mapping.file_name(), mapping.link(1));
    }
});
