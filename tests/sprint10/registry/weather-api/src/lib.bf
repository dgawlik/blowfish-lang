use http_client::send_request
use json::forecast

pub effect fn fetch_forecast(city: Str) {
    match send_request(city) {
        #Ok(body) => forecast(body)
        _ => #Err("Could not fetch forecast")
    }
}
