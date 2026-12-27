// Exercise cross-language ownership, returned structs and sequenced UI events
// without a window server, GPU, network or audio device.
#include "../ui/ui_controls_abi.hpp"
#include "../ui/model_abi.hpp"
#include "../ui/ui_presentation_abi.hpp"
#include <cassert>
#include <cmath>
#include <cstdio>
#include <memory>
using C=UiControlsModel;
using P=UiPresentationModel;
int main(){
 C ctrl;
 assert(ctrl.media(1,true));
 assert(ctrl.canHide(127));
 bool hidden=false,timer=false,popup=false;
 auto event=[&](C::Event e,uint8_t facts=127){
   auto a=ctrl.visibility(e,ctrl.canHide(facts),hidden,ctrl.held(popup),timer);
   switch(a){case C::Show:hidden=false;timer=false;break;
     case C::Hide:hidden=true;timer=false;break;
     case C::Stop:timer=false;break;
     case C::Arm:timer=true;break;
     default:break;}
   return a;
 };
 assert(C::hideMs()==1000);
 assert(event(C::Sync)==C::Arm);
 assert(event(C::Sync)==C::Keep); // snapshots don't extend timeout
 assert(ctrl.hover(true));
 assert(event(C::Sync)==C::Stop);
 assert(!ctrl.hover(true));
 assert(event(C::Expired)==C::Stop);
 assert(ctrl.hover(false));
 assert(event(C::Sync)==C::Arm);
 popup=true;
 assert(event(C::Sync)==C::Stop);
 assert(event(C::Expired)==C::Stop);
 popup=false;
 assert(event(C::TimeoutReset)==C::Arm);
 assert(event(C::Expired)==C::Hide);
 assert(!C::pointer(true,false,false,true,true,false));
 assert(!C::pointer(true,false,true,false,true,false));
 assert(C::pointer(true,false,true,true,true,false));
 assert(event(C::Sync,127^32)==C::Show); // degraded cache forces controls visible
 assert(ctrl.media(2,false)&&!ctrl.canHide(127));
 assert(event(C::TimeoutReset)==C::Stop);
 assert(ctrl.setSpeed(false,22)&&ctrl.setSpeed(true,13));
 assert(ctrl.speed()==13);
 assert(ctrl.media(3,true)&&ctrl.speed()==13&&ctrl.speed(false)==13&&ctrl.speed(true)==13);
 ctrl.retryStart(2);
 assert(ctrl.retry(1)==2&&ctrl.retry(1)==1&&ctrl.retry(1)==0);
 assert(ctrl.toggle(C::Pause,false,10));
 assert(ctrl.immediate(C::Pause,0,11)==1);
 ctrl.snapshot(); // playback state sees new backend immediately; icons may debounce
 assert(ctrl.immediate(C::Pause,0,12)==0);
 assert(ctrl.project(C::Pause,0,12)==1);
 assert(!ctrl.toggle(C::Pause,false,13));
 assert(ctrl.toggle(C::Mute,false,14));
 assert(ctrl.setVolume(250,15)==200);
 assert(ctrl.project(C::Volume,5,300000015)==200);
 assert(ctrl.project(C::Volume,5,300000016)==200);
 assert(ctrl.project(C::Mute,0,300000015)==0);
 // The actual C ABI preserves global preferences through source-type changes,
 // quiet-test backend observations and physical text scroll-line settings.
 ctrl.initPrefs(18,65);
 assert(ctrl.prefs().speed==18&&ctrl.prefs().volume==65&&!ctrl.prefs().dirty);
 assert(ctrl.media(4,false)&&ctrl.speed()==18);
 assert(ctrl.media(5,true)&&ctrl.speed()==18);
 assert(ctrl.project(C::Volume,5,~uint64_t(0))==65);
 assert(ctrl.wheel(120,999,false,7,true)==5);
 assert(ctrl.wheel(-120,0,false,1,true)==-5);
 assert(ctrl.wheel(300,50,false,2500000,true)==5);
 assert(ctrl.wheel(-300,-50,false,2500000,true)==-5);
 assert(ctrl.wheel(12,0,false,3,false)==0&&ctrl.wheel(0,10,true,1000000,false)==1);
 assert(ctrl.setVolume(66,16)==66&&ctrl.prefs().dirty==2);
 assert(ctrl.wheel(0,-1,true,1000000,false)==0);
 assert(ctrl.wheel(300,0,false,2500000,true)==5);
 assert(ctrl.setVolume(71,16,true)==71);
 assert(ctrl.wheel(-30,0,false,2500000,true)==0);
 assert(ctrl.setVolume(66,16)==66);
 assert(ctrl.wheel(300,0,false,2500000,true)==5);
 assert(ctrl.setVolume(66,16)==66);
 assert(ctrl.wheel(0,-19,true,1000000,false)==0);
 ctrl.resetWheel();
 assert(ctrl.wheel(0,20,true,1000000,false)==1);
 ctrl.resetWheel();
 assert(ctrl.setSpeed(false,20)&&ctrl.prefs().dirty==3);
 auto written=ctrl.prefs();
 assert(ctrl.setSpeed(true,21));
 ctrl.commitPrefs(written.speed,written.volume,written.dirty);
 assert(ctrl.prefs().dirty==1&&ctrl.prefs().speed==21);
 assert(ctrl.setSpeed(false,20)&&!ctrl.prefs().dirty);
 ctrl.setVolume(200,17);
 assert(!ctrl.wheel(120,0,false,7,true)&&ctrl.wheel(-120,0,false,7,true)==-5);
 ctrl.setVolume(0,18);
 assert(!ctrl.wheel(-240,0,false,0,true)&&ctrl.wheel(120,0,false,0,true)==5);


 std::unique_ptr<void,decltype(&my_ui_seek_drop)> seek(my_ui_seek_new(),my_ui_seek_drop);
 auto s=seek.get();
 my_ui_seek_source(s,3);
 my_ui_seek_requested(s,31,21.25,0);
 auto v=my_ui_seek_view(s);
 assert(v.serial==3&&v.requestedTicket==31&&v.requestedPosition==21.25);
 assert(my_ui_seek_target(s,5,1,120,5)==26.25);
 assert(my_ui_seek_settle(s,31,1,1,0,4000000000)==0); // cold seek still resolving
 assert(my_ui_seek_view(s).requestedTicket==31);
 assert(my_ui_seek_settle(s,31,0,1,1,4100000000)==1);
 assert(my_ui_seek_view(s).requestedTicket==0);
 assert(my_ui_seek_begin(s,3,21.25));
 assert(my_ui_seek_preview(s,777,4200000000,1,0)==140);
 assert(my_ui_seek_preview(s,777,4200000000,1,1)==0);
 my_ui_seek_offered(s,32,4200000000);
 v=my_ui_seek_view(s);
 assert(v.scrubbing&&v.scrubTicket==32&&v.scrubSerial==3&&v.scrubPosition==777);
 assert(my_ui_seek_preview(s,778,4210000000,1,1)==24);
 assert(my_ui_seek_cancel(s,1)==21.25);
 assert(my_ui_seek_begin(s,3,21.25));
 my_ui_seek_source(s,4);
 assert(std::isnan(my_ui_seek_cancel(s,1)));
 assert(!my_ui_seek_view(s).scrubbing);
 my_ui_seek_requested(s,33,40,0);
 assert(my_ui_seek_settle(s,34,1,1,0,1000)==2);
 my_ui_seek_stop_state(s,1);
 assert(my_ui_seek_view(s).explicitStop);

 P p;
 assert(p.setSubDelay(1000)==1000&&p.setAudioDelay(-300)==-300);
 assert(p.setScale(1.5)==1.5&&p.setPos(95)==95);
 assert(p.effectivePos(true,100,500)==78);
 assert(p.effectivePos(true,100,500)==-1);
 assert(p.effectivePos(false,100,500)==95);
 p.resetPos();
 assert(p.effectivePos(false,100,500)==95);
 auto t=p.times(2.25,10,22);
 assert(t.millis&&t.dirty==3&&!t.negative&&t.right==10);
 assert(p.times(2.25,10,22).dirty==0);
 p.setRemaining(true);t=p.times(2.25,10,22);
 assert(t.dirty==2&&t.negative&&std::abs(t.right-7.75/2.2)<1e-12);
 assert(p.setEffect(2,50)&&!p.setEffect(4,-50)&&!p.setEffect(2,75));
 auto batch=p.drainEffects();
 assert(batch.mask==20&&batch.values[2]==75&&batch.values[4]==-50);
 assert(!p.drainEffects().mask);
 // Temporal mapping is now checked independently with actual packet PTS,
 // retained byte windows and timeline pixels. This ABI classifies the status.
 assert(P::cacheKind(P::Ram,P::Healthy,P::None,true,true)==1);
 assert(P::cacheKind(P::Ram,P::Healthy,P::None,true,false)==2);
 assert(P::cacheKind(P::Ram,P::RestartRequired,P::Scanning,true,true)==8);
 assert(P::status(P::Retrying,P::None,31).kind==3);
 auto st=P::status(P::RestartRequired,P::None,31);
 assert(st.kind==2&&st.can_restart);
 st=P::status(P::RestartRequired,P::Scanning,31);
 assert(st.kind==1&&!st.can_restart);
 assert(P::status(P::Healthy,P::None,31).kind==4);
 assert(my_ui_key(0x56,2,0,1,0,0,0).action==20);
 assert(my_ui_key(0x56,3,0,1,0,0,0).action==2);
 assert(my_ui_key(0x56,2,0,1,1,1,0).action==0);
 assert(my_ui_key(0x20,0,0,0,1,1,0).action==0);
 assert(my_ui_key(0x20,0,1,0,0,0,0).action==99);
 assert(my_ui_key(0x01000000,0,0,0,1,1,1).action==1);
 assert(my_ui_key(0x01000000,0,0,0,0,1,1).action==19);
 std::puts("UI bridge sequences PASS");
}
