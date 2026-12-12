use std::env;
use std::fs::{self, File};
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let db = Path::new("secrets/routerview-dev.db");
    if env::var_os("DB_PATH").is_some() {
        return Err("unset DB_PATH to reset the default development database".into());
    }
    if !db.try_exists()? {
        println!("No local development database to reset.");
        return Ok(());
    }

    // Use the daemon's writer lock and leave the lock file in place.
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(db.with_extension("db.lock"))?;
    lock.try_lock().map_err(|err| {
        io::Error::other(format!("Stop the development backend before reset: {err}"))
    })?;
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let archive = db.with_file_name(format!("reset-{timestamp}"));
    fs::create_dir(&archive)?;
    for extension in ["db", "db-wal", "db-shm", "db-journal"] {
        let file = db.with_extension(extension);
        if file.try_exists()? {
            fs::rename(&file, archive.join(file.file_name().unwrap()))?;
        }
    }
    println!("Archived development data in {}", archive.display());
    Ok(())
}
