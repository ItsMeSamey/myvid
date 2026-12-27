#include "../ui/effect_retry.hpp"
#include <cassert>
#include <cstdio>
#include <initializer_list>
#include <string_view>
static void compactDemandRetirement(){
 using effect_retry::OverlayOwner;
 effect_retry::CompactGate compact;
 assert(!compact.demanded()&&!compact.admits(true,10));
 compact.setOwner(OverlayOwner::Popup,true);
 assert(compact.demanded()&&compact.admits(true,10));
 compact.fail(10);
 assert(!compact.admits(true,10)&&!compact.admits(true,11));
 // A logically present but clipped/invalid popup is not a release.
 assert(!compact.admits(false,12));
 assert(compact.admits(true,12));
 compact.fail(12);
 assert(compact.exhausted());
 for(auto upload:{12u,13u,1000000u}){
  assert(compact.demanded()&&!compact.admits(false,upload));
  assert(!compact.admits(true,upload));
 }
 // Overlapping owner replacement/partial closure keeps the same budget,
 // even if all remaining rectangles happen to be currently clipped.
 compact.setOwner(OverlayOwner::Tooltip,true);
 compact.setOwner(OverlayOwner::Osd,true);
 compact.setOwner(OverlayOwner::Strip,true);
 compact.setOwner(OverlayOwner::Popup,false);
 compact.setOwner(OverlayOwner::Tooltip,false);
 compact.setOwner(OverlayOwner::Osd,false);
 assert(compact.demanded()&&compact.exhausted()&&!compact.admits(false,12)&&!compact.admits(true,12));
 // Actual last-owner retirement is recorded immediately. A release and
 // subsequent reopen can coalesce without any intervening paint.
 compact.setOwner(OverlayOwner::Strip,false);
 assert(!compact.demanded());
 compact.setOwner(OverlayOwner::Popup,true);
 assert(!compact.admits(false,12)&&compact.admits(true,12));
 compact.fail(12);
 assert(!compact.admits(true,12)&&!compact.admits(true,13));
 assert(compact.admits(true,14));
 compact.fail(14);
 assert(compact.exhausted()&&!compact.admits(true,14));
 // Physical visibility retirement resets retries but preserves any
 // still-owned demand; it is one bounded opportunity on re-exposure.
 compact.reset();
 assert(compact.demanded()&&compact.admits(true,14));
 std::puts("EFFECT_COMPACT_DEMAND_RETIREMENT_PASS");
}
int main(int argc,char** argv){
 if(argc==2&&std::string_view(argv[1])=="--compact-demand-only"){
  compactDemandRetirement();
  return 0;
 }
 compactDemandRetirement();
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
 // Every actual seeking paint suppresses independent encoded evidence;
 // external margins still draw ordinary colors, and settle owes one
 // coalesced retained-frame update. Off/idle/non-seek owe nothing.
 effect_retry::SeekResume resume;
 unsigned checks=0;
 auto eligible=[&]{++checks;return true;};
 assert(!resume.settle(eligible)&&checks==0);
 for(auto axis:{1,2}){assert(resume.painted(true,true,axis));assert(resume.settle(eligible));assert(!resume.settle(eligible));}
 assert(!resume.painted(false,true,0));assert(!resume.settle(eligible));
 assert(resume.painted(true,false,0));assert(!resume.settle(eligible)&&checks==2);
 assert(!resume.painted(true,true,0));
 assert(!resume.painted(true,true,0));
 assert(resume.settle(eligible)&&checks==3);
 assert(!resume.settle(eligible)&&checks==3); // explicit + timeout cannot repeat
 // Eligibility is checked only for an obligation; hidden, stale/blank
 // and ambient disabled settlements consume it without requesting work.
 for(unsigned reason=0;reason<3;++reason){
  resume.painted(true,true,0);
  const bool ambient=reason!=0,visible=reason!=1,current=reason!=2;
  auto unavailable=[&]{++checks;return ambient&&visible&&current;};
  assert(!resume.settle(unavailable));
  assert(!resume.settle(eligible));
 }
 assert(checks==6);
 // Crossing an external geometry during seek cannot erase the current
 // independent detector obligation. A later non-seek/disabled paint,
 // blank/exposure retirement or a fresh seek clears the previous one.
 resume.painted(true,true,0);resume.painted(true,true,1);
 assert(resume.settle(eligible)&&checks==7);
 resume.painted(true,true,2);resume.painted(true,false,2);
 assert(!resume.settle(eligible)&&checks==7);
 for(unsigned boundary=0;boundary<3;++boundary){
  resume.painted(true,true,0);resume.clear();
  assert(!resume.settle(eligible));
 }
 resume.painted(true,true,0);resume.clear();resume.painted(true,true,0);
 assert(resume.settle(eligible)&&checks==8);
 assert(!resume.settle(eligible)&&checks==8);
 std::puts("EFFECT_SEEK_RESUME_PASS");
 // Source evidence can exist in either external mode. Hidden retention
 // requires the exact current still, unsuppressed state and valid texture.
 for(unsigned mask=0;mask<64;++mask){
  const bool a=mask&1,b=mask&2,c=mask&4,d=mask&8,e=mask&16,f=mask&32;
  for(bool suppressed:{false,true})
   assert(effect_retry::holdEncodedProof(a,b,c,suppressed,d,e,f)==(mask==63&&!suppressed));
 }
 std::puts("EFFECT_HIDDEN_PROOF_PASS");
 for(unsigned mask=0;mask<16;++mask)
  assert(effect_retry::sameDetectorStream(mask&1,mask&2,mask&4,mask&8)==(mask==15));
 for(unsigned mask=0;mask<8;++mask)
  assert(effect_retry::reprojectEncoded(mask&1,mask&2,mask&4)==(mask==7));
 std::puts("EFFECT_MIXED_STATE_STREAM_REPROJECT_PASS");
 // A genuinely newer current upload on the same stream may consume the
 // retained previous detector state exactly once. Static, stale, changed
 // stream, suppressed and ordinary visible cases never use this route.
 for(unsigned mask=0;mask<16;++mask)
  for(bool suppressed:{false,true})
   assert(effect_retry::resumeHeldEncoded(mask&1,mask&2,mask&4,mask&8,suppressed)==(mask==15&&!suppressed));
 std::puts("EFFECT_HELD_RESUME_ADMISSION_PASS");
 std::puts("EFFECT_RETRY_ADMISSION_PASS");
}
