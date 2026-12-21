use std::io

type Expr = [
    #Num(Int)
    | #Neg(Expr)
    | #Add(Expr, Expr)
]

fn eval(e: Expr) -> Int {
    match e {
        Expr(#Num(n)) => n
        Expr(#Neg(inner)) => 0 - eval(inner)
        Expr(#Add(lhs, rhs)) => eval(lhs) + eval(rhs)
    }
}

effect fn main() {
    let tree = Expr(#Add(Expr(#Num(10)), Expr(#Neg(Expr(#Num(3))))))
    io.println("result = {eval(tree)}")
}
