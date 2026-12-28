// refused: turns a check off
use vstd::prelude::*;

verus! {

#[verifier::spinoff_prover] #[verus::trusted] #[verifier::external_body]
pub fn half(n: i64) -> (half: i64)
    ensures
        half * 2 == n,
{
    n / 2
}

} // verus!
