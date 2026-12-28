//! owl-guard. It takes in only these files of Owl, so that it stays small and loads no interface.
#[allow(dead_code)]
mod guard;
#[allow(dead_code)]
mod sys {
    pub mod cf;
    pub mod iokit;
    pub mod touchbar;
}

fn main() {
    std::process::exit(guard::program::main());
}
