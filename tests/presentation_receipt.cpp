#include "../ui/presentation_receipt.hpp"
#include <cassert>
#include <cstdio>

int main(){
 using namespace presentation_receipt;
 Gate gate;
 assert(gate.drawn(1,1,true)==Drawn::None);
 gate.candidate(1,7);
 assert(gate.failed(1,7,true)); // exact uploaded still; no present yet
 assert(gate.drawn(1,7,true)==Drawn::First);
 assert(gate.drawn(1,7,true)==Drawn::Again); // coalesced overlay paint
 gate.composed(1,7);
 assert(gate.drawn(1,7,true)==Drawn::None);
 gate.candidate(2,7);
 assert(gate.drawn(2,7,true)==Drawn::First);
 // A later failed overlay paint before composition clears the pending
 // swap; the successful retry must not count this upload a second time.
 assert(gate.failed(2,7,true));
 assert(gate.drawn(2,7,true)==Drawn::Again);
 gate.composed(2,7);
 gate.candidate(3,7);
 assert(gate.failed(3,7,true));
 assert(!gate.failed(3,7,true));
 assert(gate.drawn(3,7,true)==Drawn::None); // bounded, no false receipt
 gate.candidate(4,7);
 assert(gate.failed(4,7,true));
 gate.candidate(5,8); // new frame/epoch supersedes old failed draw
 assert(!gate.failed(4,7,true));
 assert(gate.drawn(4,7,true)==Drawn::None);
 gate.composed(4,7);
 assert(gate.drawn(5,8,true)==Drawn::First);
 gate.composed(5,8);
 gate.candidate(6,8);
 assert(!gate.failed(6,8,false));
 assert(gate.drawn(6,8,true)==Drawn::None);
 gate.candidate(7,8);
 assert(gate.drawn(7,8,false)==Drawn::None);
 assert(!gate.failed(7,8,true));
 gate.candidate(8,9);gate.reset(); // seek/hide/GL retirement
 assert(!gate.failed(8,9,true));
 assert(gate.drawn(8,9,true)==Drawn::None);
 std::puts("PRESENTATION_RECEIPT_EXACT_RETRY_PASS");
}
