use std::io

fn add_reading(mut total: Int, value: Int) {
    total = total + value
}

effect fn main() {
    let mut total = 10
    add_reading(mut total, 4)

    let mut grid = Vec.new[Vec[Int]]()
    let mut row = Vec.new[Int]()
    row.push(1)
    grid.push(row)
    grid[0].push(2)

    io.println("total={total} grid={grid}")
}
