#include "../ui/effect_retry.hpp"
#include <cassert>
#include <cstdio>
#include <initializer_list>
int main(){
 effect_retry::Gate gate;
 assert(gate.admits(10));gate.fail(10);
 assert(!gate.admits(10)&&!gate.admits(11)&&gate.admits(12));
 gate.success();assert(gate.admits(12));
 gate.fail(13);assert(!gate.admits(14)&&gate.admits(15));gate.fail(15);
 assert(gate.exhausted()&&!gate.admits(16)&&!gate.admits(1000000));
 for(auto upload:{16u,31u,65u}){
  gate.reset();assert(gate.admits(upload));gate.fail(upload);
  assert(!gate.admits(upload)&&gate.admits(upload+2));gate.fail(upload+2);
  assert(gate.exhausted());
 }
 gate.reset();assert(gate.admits(65));
 // A queue generation has arrived, but its geometry still describes
 // external margins. Their two failures must not suppress subsequent
 // encoded-bar admission when the aspect snapshot catches up.
 effect_retry::EdgeGate edge;
 auto& external=edge.select(1);
 assert(external.admits(100));external.fail(100);
 assert(!external.admits(101)&&external.admits(102));external.fail(102);
 assert(edge.current().exhausted());
 auto& encoded=edge.select(0);
 assert(encoded.admits(102));encoded.fail(102);
 assert(!encoded.admits(103)&&encoded.admits(104));encoded.fail(104);
 assert(edge.current().exhausted());
 // Repeated geometry oscillation and either external axis are still
 // bounded after both modes exhaust. No per-mode-change reset/spin.
 for(auto upload:{104u,105u,10000u}){
  assert(!edge.select(0).admits(upload));
  assert(!edge.select(1).admits(upload));
  assert(!edge.select(2).admits(upload));
 }
 // An actual exposure retirement or source/explicit re-enable resets
 // both gates; a same-upload retained still can try again.
 edge.reset();
 assert(edge.select(0).admits(104));
 edge.select(0).fail(104);
 assert(!edge.select(0).admits(104));
 assert(edge.select(1).admits(104));edge.select(2).success();
 assert(!edge.select(0).admits(105)&&edge.select(0).admits(106));
 edge.reset();
 assert(edge.select(0).admits(106)&&edge.select(1).admits(106));
 std::puts("EFFECT_RETRY_ADMISSION_PASS");
}
