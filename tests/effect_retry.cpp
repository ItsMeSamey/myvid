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
 // Only an actual encoded-border paint suppressed by seeking owes a
 // final retained-frame update. External margins still draw during seek;
 // off, idle and visible non-seek paints owe nothing.
 effect_retry::SeekResume resume;
 unsigned checks=0;
 auto eligible=[&]{++checks;return true;};
 assert(!resume.settle(eligible)&&checks==0);
 for(auto axis:{1,2}){assert(resume.painted(true,true,axis));assert(!resume.settle(eligible));}
 assert(!resume.painted(false,true,0));assert(!resume.settle(eligible));
 assert(resume.painted(true,false,0));assert(!resume.settle(eligible)&&checks==0);
 assert(!resume.painted(true,true,0));
 assert(!resume.painted(true,true,0));
 assert(resume.settle(eligible)&&checks==1);
 assert(!resume.settle(eligible)&&checks==1); // explicit + timeout cannot repeat
 // Eligibility is checked only for an obligation; hidden, stale/blank
 // and ambient disabled settlements consume it without requesting work.
 for(unsigned reason=0;reason<3;++reason){
  resume.painted(true,true,0);
  const bool ambient=reason!=0,visible=reason!=1,current=reason!=2;
  auto unavailable=[&]{++checks;return ambient&&visible&&current;};
  assert(!resume.settle(unavailable));
  assert(!resume.settle(eligible));
 }
 assert(checks==4);
 // A later non-encoded paint, blank/exposure retirement or fresh seek
 // clears the previous obligation. The fresh paint may owe its own one.
 resume.painted(true,true,0);resume.painted(true,true,1);
 assert(!resume.settle(eligible)&&checks==4);
 for(unsigned boundary=0;boundary<3;++boundary){
  resume.painted(true,true,0);resume.clear();
  assert(!resume.settle(eligible));
 }
 resume.painted(true,true,0);resume.clear();resume.painted(true,true,0);
 assert(resume.settle(eligible)&&checks==5);
 assert(!resume.settle(eligible)&&checks==5);
 std::puts("EFFECT_SEEK_RESUME_PASS");
 // Only the exact current encoded-state strip is non-recreatable. A
 // replaced frame, changed geometry, external margin, blank/disabled
 // surface, failed or absent texture cannot reuse its detector proof.
 for(unsigned mask=0;mask<64;++mask){
  const bool a=mask&1,b=mask&2,c=mask&4,d=mask&8,e=mask&16,f=mask&32;
  for(int axis:{0,1,2})
   assert(effect_retry::holdEncodedProof(a,b,c,axis,d,e,f)==(mask==63&&axis==0));
 }
 std::puts("EFFECT_HIDDEN_PROOF_PASS");
 std::puts("EFFECT_RETRY_ADMISSION_PASS");
}
