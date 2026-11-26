use cozmo::{Client, connection::ROBOT_ADDR, lights::Color};
use std::time::Duration;

fn main() -> cozmo::Result<()> {
    let address = std::env::args().nth(1).unwrap_or_else(|| ROBOT_ADDR.into());
    let mut robot = Client::connect(address, Duration::from_secs(5))?;
    robot.set_all_backpack_lights(Color::GREEN)?;
    robot.wait(Duration::from_secs(1))?;
    println!("Robot: {:?}", robot.body_info);
    println!("State: {:?}", robot.robot_state);
    robot.set_all_backpack_lights(Color::OFF)?;
    robot.disconnect()
}
