use larp_shader::bitread::{Entry, Reader};

pub fn instruction_records(bitcode: &[u8]) -> usize {
    const MODULE: u64 = 8;
    const FUNCTION: u64 = 12;
    const DECLARE_BLOCKS: u64 = 1;
    let mut reader = Reader::new(bitcode);
    let mut blocks = Vec::new();
    let mut count = 0;
    while !reader.at_end() {
        match reader.next().expect("read emitted DXIL bitcode") {
            Entry::Block(0) => reader.enter().unwrap(), // BLOCKINFO is consumed by enter.
            Entry::Block(id @ (MODULE | FUNCTION)) => {
                reader.enter().unwrap();
                blocks.push(id);
            }
            Entry::Block(_) => reader.skip().unwrap(),
            Entry::End => { blocks.pop().unwrap(); }
            Entry::Record(record) if blocks.last() == Some(&FUNCTION) && record.code != DECLARE_BLOCKS => {
                count += 1;
            }
            Entry::Record(_) => {}
        }
    }
    count
}
