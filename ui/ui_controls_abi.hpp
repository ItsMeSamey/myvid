#pragma once
#include <cstdint>
struct UiControlView { int32_t audioSpeed,videoSpeed,currentSpeed;uint8_t audioOnly,hovered,reserved[2]; };
static_assert(sizeof(UiControlView)==16,"controls state ABI");
struct ControlPrefs { int32_t speed,volume;uint8_t dirty,reserved[3]; };
static_assert(sizeof(ControlPrefs)==12,"controls preferences ABI");
// The window thread exclusively owns this opaque Rust allocation.
extern "C" {
 void* my_ui_controls_new();
 void my_ui_controls_drop(void*);
 uint8_t my_ui_controls_can_hide(void*,uint8_t);
 uint8_t my_ui_controls_held(void*,uint8_t);
 uint8_t my_ui_controls_visibility(void*,uint8_t,uint8_t,uint8_t,uint8_t,uint8_t);
 uint8_t my_ui_controls_hover(void*,uint8_t);
 uint8_t my_ui_controls_pointer(uint8_t,uint8_t,uint8_t,uint8_t,uint8_t,uint8_t);
 int32_t my_ui_controls_hide_ms();
 int32_t my_ui_controls_wheel(void*,int32_t,int32_t,uint8_t,int32_t,uint8_t);
 void my_ui_controls_reset_wheel(void*);
 uint8_t my_ui_controls_alt(void*,uint8_t,uint8_t,uint8_t);
 int32_t my_ui_controls_project(void*,uint8_t,int32_t,uint64_t);
 int32_t my_ui_controls_immediate(void*,uint8_t,int32_t,uint64_t);
 void my_ui_controls_snapshot(void*);
 int32_t my_ui_controls_toggle(void*,uint8_t,uint8_t,uint64_t);
 int32_t my_ui_controls_volume(void*,int32_t,uint64_t,uint8_t);
 void my_ui_controls_prefs_init(void*,int32_t,int32_t);
 ControlPrefs my_ui_controls_prefs(void*);
 void my_ui_controls_prefs_committed(void*,int32_t,int32_t,uint8_t);
 UiControlView my_ui_controls_view(void*);
 uint8_t my_ui_controls_set_speed(void*,uint8_t,int32_t);
 uint8_t my_ui_controls_media(void*,uint64_t,uint8_t);
 void my_ui_controls_retry_start(void*,uint8_t);
 uint8_t my_ui_controls_retry(void*,double);
}
class UiControlsModel {
 void* p=my_ui_controls_new();
public:
 enum Event:uint8_t{Sync=0,TimeoutReset=1,Expired=2};
 enum Action:uint8_t{Keep=0,Show=1,Hide=2,Stop=3,Arm=4};
 enum Intent:uint8_t{Pause=0,Mute=1,Volume=2};
 UiControlsModel()=default;
 ~UiControlsModel(){my_ui_controls_drop(p);}
 UiControlsModel(const UiControlsModel&)=delete;
 UiControlsModel& operator=(const UiControlsModel&)=delete;
 bool canHide(uint8_t facts)const{return my_ui_controls_can_hide(p,facts);}
 bool held(bool interacting)const{return my_ui_controls_held(p,interacting);}
 Action visibility(Event event,bool canHide,bool hidden,bool held,bool timer)const{return Action(my_ui_controls_visibility(p,event,canHide,hidden,held,timer));}
 bool hover(bool v){return my_ui_controls_hover(p,v);}
 UiControlView view()const{return my_ui_controls_view(p);}
 bool hovered()const{return view().hovered;}
 static bool pointer(bool known,bool over,bool lower,bool moved,bool motion,bool activation){return my_ui_controls_pointer(known,over,lower,moved,motion,activation);}
 static int hideMs(){return my_ui_controls_hide_ms();}
 int wheel(int angle,int pixel,bool angleNull,int factor,bool physical){return my_ui_controls_wheel(p,angle,pixel,angleNull,factor,physical);}
 void resetWheel(){my_ui_controls_reset_wheel(p);}
 uint8_t alt(bool isAlt,bool press,bool repeat){return my_ui_controls_alt(p,isAlt,press,repeat);}
 int project(Intent which,int backend,uint64_t now)const{return my_ui_controls_project(p,which,backend,now);}
 int immediate(Intent which,int backend,uint64_t now)const{return my_ui_controls_immediate(p,which,backend,now);}
 void snapshot(){my_ui_controls_snapshot(p);}
 bool toggle(Intent which,bool backend,uint64_t now){return my_ui_controls_toggle(p,which,backend,now);}
 int setVolume(int v,uint64_t now,bool fromWheel=false){return my_ui_controls_volume(p,v,now,fromWheel);}
 void initPrefs(int speed,int volume){my_ui_controls_prefs_init(p,speed,volume);}
 ControlPrefs prefs()const{return my_ui_controls_prefs(p);}
 void commitPrefs(int speed,int volume,uint8_t mask){my_ui_controls_prefs_committed(p,speed,volume,mask);}
 int speed(bool audio)const{const auto v=view();return audio?v.audioSpeed:v.videoSpeed;}
 int speed()const{return view().currentSpeed;}
 bool setSpeed(bool audio,int rate){return my_ui_controls_set_speed(p,audio,rate);}
 bool audioOnly()const{return view().audioOnly;}
 bool media(uint64_t serial,bool moving){return my_ui_controls_media(p,serial,moving);}
 void retryStart(uint8_t n){my_ui_controls_retry_start(p,n);}
 uint8_t retry(double backend){return my_ui_controls_retry(p,backend);}
};
