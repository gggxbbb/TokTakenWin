use std::{env, io::{self,Write}, process::{Command,Stdio}};

fn main() -> io::Result<()> {
    let exe=env::current_exe()?.with_file_name("TokTakenWin.exe");
    let mut args=env::args_os().skip(1).peekable();
    if args.peek().is_none() {
        Command::new(exe).spawn()?;
        return Ok(())
    }
    // 通过管道接收 Windows 图形子系统的输出，供 PowerShell 和脚本使用。
    let mut child=Command::new(exe).args(args).stdin(Stdio::inherit())
        .stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let mut errors=child.stderr.take().expect("stderr pipe");
    let error_reader=std::thread::spawn(move||io::copy(&mut errors,&mut io::stderr().lock()));
    io::copy(&mut child.stdout.take().expect("stdout pipe"),&mut io::stdout().lock())?;
    let exit=child.wait()?;
    error_reader.join().map_err(|_|io::Error::other("无法读取错误消息"))??;
    io::stdout().flush()?;
    std::process::exit(exit.code().unwrap_or(1));
}
