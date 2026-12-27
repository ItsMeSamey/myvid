#include <algorithm>
#include <array>
#pragma once
#include <QtWidgets>
#include <QPainterPath>
#include <functional>
#include <cmath>
#include <cstdio>
#include <limits>

#include <smallthingz/myvid/transport_controls.hpp>
#include <smallthingz/myvid/timeline_paint.hpp>
#include <smallthingz/myvid/timeline_widget.hpp>
using smallthingz::myvid::TransportTextButton;
using smallthingz::myvid::IconButton;
using smallthingz::myvid::TimelineClockFormat;
using smallthingz::myvid::TimelineTrack;
using smallthingz::myvid::timelineClockFont;

// Stable GUI-thread ABI; model stays Rust-owned, Qt owns only view resources.
struct TimelineSample { int32_t tick;uint8_t changed,running,reserved[2]; };
struct TimelineView { double duration,position;int32_t interval,reserved; };
static_assert(sizeof(TimelineSample)==8&&sizeof(TimelineView)==24,"timeline ABI");
extern "C" {
void* my_ui_timeline_new();
void my_ui_timeline_drop(void*);
uint8_t my_ui_timeline_duration(void*,double);
int my_ui_timeline_rate(void*,double,double);
int my_ui_timeline_slider(void*,double,uint8_t);
double my_ui_timeline_seconds(void*,int,uint8_t);
TimelineSample my_ui_timeline_sample(void*,double,uint8_t,double,uint64_t);
TimelineView my_ui_timeline_view(void*,uint64_t,double,uint8_t);
}
// Private statically bound Rust model adapter. The shared widget consumes
// ordinary values rather than the wire structs or private C ABI.
class RustTimelineModel {
 void* const handle=my_ui_timeline_new();
public:
 RustTimelineModel()=default;
 RustTimelineModel(const RustTimelineModel&)=delete;
 RustTimelineModel& operator=(const RustTimelineModel&)=delete;
 ~RustTimelineModel(){my_ui_timeline_drop(handle);}
 bool setDuration(double seconds){return my_ui_timeline_duration(handle,seconds);}
 int setFrameRate(double fps,double timeBase){return my_ui_timeline_rate(handle,fps,timeBase);}
 int sliderForSeconds(double seconds)const{return my_ui_timeline_slider(handle,seconds,0);}
 int sliderForFraction(double fraction)const{return my_ui_timeline_slider(handle,fraction,1);}
 double secondsForSlider(int tick)const{return my_ui_timeline_seconds(handle,tick,0);}
 double seekSecondsForSlider(int tick)const{return my_ui_timeline_seconds(handle,tick,1);}
 smallthingz::myvid::TimelineModelSample sample(double seconds,bool playing,double speed,uint64_t now){
  const auto value=my_ui_timeline_sample(handle,seconds,playing,speed,now);
  return {value.tick,value.changed!=0,value.running!=0};
 }
 smallthingz::myvid::TimelineModelView view(uint64_t now,double physicalSpan,bool freeze)const{
  const auto value=my_ui_timeline_view(handle,now,physicalSpan,freeze);
  return {value.duration,value.position,value.interval};
 }
};
using Timeline=smallthingz::myvid::TimelineWidget<RustTimelineModel>;
