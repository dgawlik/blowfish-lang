use std::io
use std::fs
use weather_api::fetch_forecast

effect fn main() {
    let forecast = match fetch_forecast("Warsaw") {
        #Ok(text) => text
        #Err(msg) => {
            io.eprintln("Request failed: {msg}")
            return ()
        }
    }

    match fs.write_text("./out/forecast.txt", forecast) {
        #Ok(())       => io.println("Saved forecast to ./out/forecast.txt")
        #IoError(err) => io.eprintln("Write error: {err}")
    }
}
