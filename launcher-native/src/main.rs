#![cfg_attr(not(test), windows_subsystem = "windows")]
mod config;
mod theme;
mod ui;

fn main() {
    if let Err(e) = run() {
        let mut args = std::env::args().skip(1);
        if args.next().as_deref() == Some("--print") {
            if let Some(dest) = args.next() {
                let _ = std::fs::write(format!("{dest}.error"), e.to_string());
            }
        } else {
            ui::error(&e.to_string());
        }
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let root = config::root()?;
    let home = config::home()?;
    let mut defs = config::schema()?;
    ui::add_devices(&mut defs);
    let mut s = config::load(&home, &mut defs)?;
    let mut args = std::env::args().skip(1);
    if let Some(arg) = args.next() {
        if arg == "--probe-ui" {
            return ui::run(root, home, defs, s, true);
        }
        if arg != "--print" {
            return Err("Argumento desconhecido.".into());
        }
        // A file makes dry runs verifiable even in a GUI-subsystem executable.
        let dest = args.next().ok_or("--print requer um arquivo de saída")?;
        for item in args {
            let (id, value) = item.split_once('=').ok_or("Use id=valor")?;
            let o = defs
                .iter()
                .find(|o| o.id == id)
                .ok_or("Opção desconhecida")?;
            if !o.values.iter().any(|c| c.key == value) {
                return Err("Valor desconhecido".into());
            }
            config::set(&mut s, id, value);
        }
        let vars = config::vars(&root, &home, &s)?;
        std::fs::write(
            dest,
            vars.iter()
                .map(|(k, v)| format!("{k}={v}\n"))
                .collect::<String>(),
        )?;
        return Ok(());
    }
    ui::run(root, home, defs, s, false)
}
