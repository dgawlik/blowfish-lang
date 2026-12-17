use weather_api::fetch_forecast
use std::testing

effect fn test_warsaw() {
    testing.assert_eq(fetch_forecast("Warsaw"), #Ok("Sunny"))
}
