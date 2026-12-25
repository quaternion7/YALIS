#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let valid_info = args.is_empty() || args == ["--info"];
    let observe = args == ["--observe-repeat", "--interactive"];
    if !valid_info && !observe {
        eprintln!("Usage: yalis-windows-probe [--info | --observe-repeat --interactive]");
        std::process::exit(2);
    }
    #[cfg(windows)]
    if let Err(error) = windows::run(observe) {
        eprintln!("Windows probe failed: {error}");
        std::process::exit(1);
    }
    #[cfg(not(windows))]
    {
        eprintln!("Native modes require Windows; aggregate-audit tests run on any host.");
        std::process::exit(1);
    }
}
