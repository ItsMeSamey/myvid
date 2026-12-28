#include "../ui/effect_retry.hpp"
#include <cassert>
#include <cstdio>
#include <initializer_list>
#include <string_view>
static void staticRetryTicket(){
 using effect_retry::Gate;using effect_retry::EdgeGate;
 Gate gate;gate.fail(17);const auto first=gate.queueStatic(17);
 assert(first&&!gate.queueStatic(17)&&!gate.queueStatic(18)&&!gate.admits(17)&&!gate.admits(18)&&gate.admits(19));
 assert(!gate.permitStatic(first,18)&&gate.permitStatic(first,17)&&gate.admits(17,true)&&!gate.admits(17)&&!gate.admits(18));
 assert(!gate.permitStatic(first,17)&&!gate.queueStatic(17));gate.fail(17);
 assert(gate.exhausted()&&!gate.admits(17)&&!gate.admits(19)&&!gate.queueStatic(17));
 gate.reset();gate.fail(17);const auto next=gate.queueStatic(17);assert(next&&next!=first&&!gate.permitStatic(first,17));
 gate.cancelStatic(first);assert(!gate.queueStatic(17));gate.cancelStatic(next);const auto requeued=gate.queueStatic(17);assert(requeued&&requeued!=next&&!gate.permitStatic(next,17));
 assert(gate.permitStatic(requeued,17));gate.retireStatic();assert(!gate.admits(17,true)&&!gate.permitStatic(requeued,17)&&gate.admits(19));
 gate.success();assert(!gate.permitStatic(next,17)&&gate.admits(17));
 EdgeGate edge;auto& encoded=edge.select(0);encoded.fail(1);const auto old=encoded.queueStatic(1);auto& external=edge.select(1);
 external.fail(1);const auto ext=external.queueStatic(1);assert(ext&&!external.admits(1));
 edge.reset();assert(!encoded.permitStatic(old,1)&&!external.permitStatic(ext,1));
 effect_retry::CompactGate compact;using effect_retry::OverlayOwner;
 compact.setOwner(OverlayOwner::Popup,true);compact.fail(42);const auto crop=compact.queueStatic(42);assert(crop&&compact.ownerMask()==1);
 compact.setOwner(OverlayOwner::Tooltip,true);assert(!compact.permitStatic(crop,42)&&!compact.admits(true,42,true));
 const auto changed=compact.queueStatic(42);assert(changed&&changed!=crop&&compact.permitStatic(changed,42));
 assert(compact.admits(true,42,true)&&!compact.admits(true,42)&&!compact.admits(false,42,true));
 compact.retireStatic();assert(!compact.admits(true,42,true)&&!compact.permitStatic(changed,42));
 compact.setOwner(OverlayOwner::Popup,false);assert(compact.demanded()&&!compact.admits(true,42));
 compact.setOwner(OverlayOwner::Tooltip,false);compact.setOwner(OverlayOwner::Popup,true);assert(compact.admits(true,42)&&!compact.permitStatic(changed,42));
 compact.fail(42);const auto terminal=compact.queueStatic(42);assert(terminal&&compact.permitStatic(terminal,42));compact.fail(42);
 assert(compact.exhausted()&&!compact.queueStatic(42)&&!compact.admits(true,42,true)&&!compact.admits(true,44));
 puts("STATIC_COMPACT_OWNER_TICKET_PASS");
 puts("STATIC_EDGE_RETRY_EXACT_FAILURE_TICKET_PASS");
}
static void programFactoryRetry(){
 using effect_retry::ProgramSlot;
 // This is the same cache helper used by the production GL program slots.
 // The factory simulates the first shader link/bind failing, then succeeding.
 ProgramSlot<int> slot;
 effect_retry::Gate gate;
 unsigned attempts=0;
 auto factory=[&]() -> std::unique_ptr<int>{
  if(++attempts==1)return {};
  return std::make_unique<int>(42);
 };
 auto paint=[&](std::uint64_t upload){
  if(!gate.admits(upload))return static_cast<int*>(nullptr);
  auto* program=slot.ensure(factory);
  if(program)gate.success();else gate.fail(upload);
  return program;
 };
 assert(!paint(10)&&attempts==1);
 for(auto upload:{10u,10u,11u,11u})assert(!paint(upload)&&attempts==1);
 auto* program=paint(12);assert(program&&*program==42&&attempts==2);
 for(auto upload:{12u,13u,1000u})assert(paint(upload)==program&&attempts==2);
 // A queue/source reset renews the gate, not a known valid program.
 gate.reset();assert(paint(1001)==program&&attempts==2);
 // Permanent failure is bounded per owner/source; repeated paints do not
 // compile forever, and a real new source gets a new bounded opportunity.
 ProgramSlot<int> permanent;
 effect_retry::Gate exhausted;
 unsigned permanentAttempts=0;
 auto failedPaint=[&](std::uint64_t upload){
  if(exhausted.admits(upload)){
   assert(!permanent.ensure([&]() -> std::unique_ptr<int>{++permanentAttempts;return {};}));
   exhausted.fail(upload);
  }
 };
 for(auto upload:{10u,10u,11u,12u,12u,13u,1000000u})failedPaint(upload);
 assert(permanentAttempts==2&&exhausted.exhausted());
 exhausted.reset();failedPaint(1000000);assert(permanentAttempts==3&&!exhausted.exhausted());
 // Overlay prefilter may already be valid when the reduction factory
 // fails. A retry must retain the successful first program and retry only
 // the missing second program, not allocate both again.
 ProgramSlot<int> scene,result;
 effect_retry::CompactGate compact;
 compact.setOwner(effect_retry::OverlayOwner::Popup,true);
 unsigned sceneAttempts=0,resultAttempts=0;
 auto overlay=[&](std::uint64_t upload){
  if(!compact.admits(true,upload))return false;
  assert(scene.ensure([&]{++sceneAttempts;return std::make_unique<int>(1);}));
  auto* made=result.ensure([&]() -> std::unique_ptr<int>{if(++resultAttempts==1)return {};return std::make_unique<int>(2);});
  if(!made){compact.fail(upload);return false;}
  compact.success();return true;
 };
 assert(!overlay(20)&&sceneAttempts==1&&resultAttempts==1);
 assert(!overlay(20)&&!overlay(21)&&sceneAttempts==1&&resultAttempts==1);
 assert(overlay(22)&&sceneAttempts==1&&resultAttempts==2);
 compact.setOwner(effect_retry::OverlayOwner::Popup,false);
 compact.setOwner(effect_retry::OverlayOwner::Popup,true);
 assert(overlay(22)&&sceneAttempts==1&&resultAttempts==2);
 slot.reset();assert(paint(1002)&&attempts==3);
 std::puts("EFFECT_OPTIONAL_PROGRAM_FACTORY_RETRY_PASS");
}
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
static void compactErrorAttribution(){
 using effect_retry::CompactErrorFence;
 using effect_retry::finishCompactDraw;
 CompactErrorFence fence;
 unsigned reads=0,retirements=0;
 auto clean=[&]{++reads;return 0;};
 assert(fence.beforeEffects(false,clean)&&reads==0);
 auto boundary=finishCompactDraw(clean,[&]{++retirements;return true;});
 assert(boundary.committed&&boundary.edgeSafe&&reads==1&&retirements==0);
 // More than one real error flag can be pending, including cleanup's
 // failure. Drain to the first clean receipt before the next edge draw.
 unsigned errors=3;
 auto queued=[&]{++reads;if(errors){--errors;return 1;}return 0;};
 boundary=finishCompactDraw(queued,[&]{++retirements;return fence.afterFailure(queued);});
 assert(!boundary.committed&&boundary.edgeSafe&&errors==0&&retirements==1);
 const unsigned after=reads;
 assert(fence.beforeEffects(true,clean)&&reads==after);
 // Persistent or context-lost errors are bounded. A later edge-only
 // paint cannot inherit the old compact error or consume an edge retry.
 auto stuck=[&]{++reads;return 1;};
 boundary=finishCompactDraw(stuck,[&]{++retirements;return fence.afterFailure(stuck);});
 assert(!boundary.committed&&!boundary.edgeSafe&&reads==after+9&&retirements==2);
 const auto pending=reads;
 assert(!fence.beforeEffects(false,clean)&&reads==pending);
 assert(!fence.beforeEffects(true,stuck)&&reads==pending+8);
 assert(fence.beforeEffects(true,clean)&&reads==pending+9);
 // A genuinely replaced context has no outstanding old GL error flags.
 boundary=finishCompactDraw(stuck,[&]{return fence.afterFailure(stuck);});
 assert(!boundary.edgeSafe);
 fence.resetContext();const auto reset=reads;
 assert(fence.beforeEffects(true,clean)&&reads==reset);
 std::puts("EFFECT_COMPACT_ERROR_ATTRIBUTION_PASS");
}
int main(int argc,char** argv){
 if(argc==2&&std::string_view(argv[1])=="--static-retry-only"){staticRetryTicket();return 0;}
 if(argc==2&&std::string_view(argv[1])=="--compact-error-only"){compactErrorAttribution();return 0;}
 compactErrorAttribution();
 if(argc==2&&std::string_view(argv[1])=="--compact-demand-only"){
  compactDemandRetirement();
  return 0;
 }
 compactDemandRetirement();
 programFactoryRetry();
 staticRetryTicket();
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
