use std::{
    env, fs,
    io::{self, Read},
    path::PathBuf,
    process::ExitCode,
};

fn main() -> io::Result<ExitCode> {
    let args: Vec<_> = env::args().skip(1).collect();
    if args == ["show", "-Av", "mouse"] {
        println!("on");
        return Ok(ExitCode::SUCCESS);
    }
    if args != ["load-buffer", "-w", "-"] {
        return Ok(ExitCode::from(2));
    }
    let path = PathBuf::from(env::var_os("CODENESS_TEST_COPY_RECEIPT").expect("test receipt path"));
    fs::write(path.with_extension("started"), b"load-buffer")?;
    let mut bytes = Vec::new();
    io::stdin().read_to_end(&mut bytes)?;
    let pending = path.with_extension("pending");
    fs::write(&pending, bytes)?;
    fs::rename(pending, path)?;
    Ok(ExitCode::SUCCESS)
}
