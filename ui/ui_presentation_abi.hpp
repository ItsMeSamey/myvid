#pragma once
#include <cstdint>
struct UiPrefsView { double scale;int32_t position,subDelay,audioDelay;uint8_t remaining,reserved[3]; };
static_assert(sizeof(UiPrefsView)==24,"presentation prefs ABI");
struct UiTimeView { double left,right;uint8_t dirty,negative,millis,reserved[5]; };
struct UiCacheView { double left,right;uint8_t kind,known,reserved[6]; };
struct UiEffectBatch { int32_t values[5];uint32_t mask; };
struct UiStatusView { uint8_t kind,can_restart; };
static_assert(sizeof(UiTimeView)==24&&sizeof(UiCacheView)==24&&sizeof(UiEffectBatch)==24&&sizeof(UiStatusView)==2,"presentation ABI");
extern "C" {
 void* my_ui_presentation_new();
 void my_ui_presentation_drop(void*);
 UiPrefsView my_ui_presentation_prefs(void*,uint8_t,int32_t,double);
 int32_t my_ui_presentation_effective_pos(void*,uint8_t,int32_t,int32_t);
 void my_ui_presentation_reset_pos(void*);
 UiTimeView my_ui_presentation_times(void*,double,double,int32_t);
 uint8_t my_ui_presentation_effect_set(void*,uint8_t,int32_t);
 int32_t my_ui_presentation_effect_value(void*,uint8_t,int32_t);
 UiEffectBatch my_ui_presentation_effect_drain(void*);
 UiCacheView my_ui_presentation_cache(uint8_t,uint8_t,uint8_t,uint8_t,double,uint64_t,uint64_t,uint64_t);
 UiStatusView my_ui_presentation_status(uint8_t,uint8_t,uint8_t);
}
class UiPresentationModel {
 void* p=my_ui_presentation_new();
public:
 enum CacheMode:uint8_t{NoCache=0,Ram=1,Adaptive=2,Zip=3,Direct=4};
 enum Health:uint8_t{Healthy=0,Retrying=1,RestartRequired=2};
 enum Restart:uint8_t{None=0,Scanning=1,Failed=2};
 UiPresentationModel()=default;
 ~UiPresentationModel(){my_ui_presentation_drop(p);}
 UiPresentationModel(const UiPresentationModel&)=delete;
 UiPresentationModel& operator=(const UiPresentationModel&)=delete;
 UiPrefsView prefs(uint8_t event=0,int integer=0,double real=0)const{return my_ui_presentation_prefs(p,event,integer,real);}
 double scale()const{return prefs().scale;}
 double setScale(double v){return prefs(1,0,v).scale;}
 int pos()const{return prefs().position;}
 int setPos(int v){return prefs(2,v).position;}
 int subDelay()const{return prefs().subDelay;}
 int setSubDelay(int v){return prefs(3,v).subDelay;}
 int audioDelay()const{return prefs().audioDelay;}
 int setAudioDelay(int v){return prefs(4,v).audioDelay;}
 int effectivePos(bool visible,int bar,int host){return my_ui_presentation_effective_pos(p,visible,bar,host);}
 void resetPos(){my_ui_presentation_reset_pos(p);}
 bool remaining()const{return prefs().remaining;}
 void setRemaining(bool v){prefs(5,v);}
 UiTimeView times(double at,double duration,int speed){return my_ui_presentation_times(p,at,duration,speed);}
 bool setEffect(uint8_t i,int v){return my_ui_presentation_effect_set(p,i,v);}
 int effect(uint8_t i,int fallback)const{return my_ui_presentation_effect_value(p,i,fallback);}
 UiEffectBatch drainEffects(){return my_ui_presentation_effect_drain(p);}
 static UiCacheView cache(CacheMode mode,Health health,Restart restart,bool http,double duration,uint64_t length,uint64_t start,uint64_t end){return my_ui_presentation_cache(mode,health,restart,http,duration,length,start,end);}
 static UiStatusView status(Health health,Restart restart,uint8_t facts){return my_ui_presentation_status(health,restart,facts);}
};
