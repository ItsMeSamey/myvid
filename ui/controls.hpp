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
class Timeline final : public QSlider {
 static constexpr int fineRange=1000000000;
 void* const model=my_ui_timeline_new();
 bool previewing=false,estimatedRanges=false,staleRanges=false,presentationEnabled=true;
 QString cacheHint;
 QPair<double,double> currentPacket{0.,0.};uint8_t packetCache=0;
 QElapsedTimer clock;
 QTimer animation;
 QVector<QPair<double,double>> cacheRanges;
 uint64_t now()const{return uint64_t(clock.nsecsElapsed());}
 TimelineTrack track()const{return TimelineTrack(width(),(layoutDirection()==Qt::RightToLeft)!=invertedAppearance());}
 TimelineView view(bool animation=false)const{return my_ui_timeline_view(model,now(),animation?track().span*devicePixelRatioF():0.,!animation||!isVisible()||isSliderDown()||previewing);}
 void refreshAnimation(){
  if(!presentationEnabled){animation.stop();return;}
  const auto interval=view(true).interval;
  if(!interval){animation.stop();return;}
  if(!animation.isActive()||animation.interval()!=interval)animation.start(interval);
 }
public:
 std::function<void(QWidget*,QPoint,const QString&)> hint;
 explicit Timeline(QWidget* parent=nullptr):QSlider(Qt::Horizontal,parent){
  clock.start();setRange(0,fineRange);setFixedHeight(20);setMouseTracking(true);setCursor(Qt::PointingHandCursor);setFocusPolicy(Qt::NoFocus);
  animation.setTimerType(Qt::PreciseTimer);connect(&animation,&QTimer::timeout,this,[this]{if(presentationEnabled)update();refreshAnimation();});
 }
 ~Timeline()override{my_ui_timeline_drop(model);}
 void setPresentationEnabled(bool enabled){if(presentationEnabled==enabled)return;presentationEnabled=enabled;if(enabled){refreshAnimation();update();}else animation.stop();}
 void setDuration(double n){if(my_ui_timeline_duration(model,n)){refreshAnimation();update();}}
 void setFrameRate(double n,double timeBase=0){setSingleStep(my_ui_timeline_rate(model,n,timeBase));}
 int sliderForSeconds(double seconds)const{return my_ui_timeline_slider(model,seconds,0);}
 double secondsForSlider(int n)const{return my_ui_timeline_seconds(model,n,0);}
 double seekSecondsForSlider(int n)const{return my_ui_timeline_seconds(model,n,1);}
 double displayedSeconds()const{return isSliderDown()?secondsForSlider(sliderPosition()):view().position;}
 void setPositionSeconds(double seconds){setPlaybackSample(seconds,false);}
 void setPlaybackSample(double seconds,bool playing,double speed=1){
  const auto sample=my_ui_timeline_sample(model,seconds,playing,speed,now());
  const bool changed=!isSliderDown()&&sliderPosition()!=sample.tick;
  if(changed){QSignalBlocker block(this);setSliderPosition(sample.tick);}
  if(sample.changed||changed)update();
  if(sample.running)refreshAnimation();else animation.stop();
 }
 void setCacheRanges(const std::array<QPair<double,double>,8>& ranges,int count,bool estimated=false,bool stale=false){
  count=qBound(0,count,8);
  if(cacheRanges.size()==count&&std::equal(cacheRanges.cbegin(),cacheRanges.cend(),ranges.begin())&&estimatedRanges==estimated&&staleRanges==stale)return;
  cacheRanges.resize(count);std::copy_n(ranges.begin(),count,cacheRanges.begin());estimatedRanges=estimated;staleRanges=stale;update();
 }
 void setCacheWindow(double first,double last,bool estimated=true,bool stale=false){
  if(!std::isfinite(first)||!std::isfinite(last)||last<=first){if(!cacheRanges.isEmpty()){cacheRanges.clear();update();}estimatedRanges=false;staleRanges=false;return;}
  if(estimatedRanges==estimated&&staleRanges==stale&&cacheRanges.size()==1&&cacheRanges.front()==QPair<double,double>(first,last))return;
  estimatedRanges=estimated;staleRanges=stale;cacheRanges.resize(1);cacheRanges[0]={first,last};update();
 }
 void setPreviewing(bool value){if(previewing==value)return;previewing=value;setAccessibleDescription(value?QString("Scrub preview; release to seek"):QString());refreshAnimation();update();}
 void setCacheHint(const QString& hint){if(cacheHint!=hint)cacheHint=hint;}
 void setCurrentPacket(double first,double last,uint8_t state){currentPacket={first,last};packetCache=state;}

protected:
 int at(qreal x)const{return my_ui_timeline_slider(model,double(track().fraction(x)),1);}
 void showEvent(QShowEvent* e)override{QSlider::showEvent(e);refreshAnimation();}
 void hideEvent(QHideEvent* e)override{animation.stop();QSlider::hideEvent(e);}
 void resizeEvent(QResizeEvent* e)override{QSlider::resizeEvent(e);refreshAnimation();}
 void mousePressEvent(QMouseEvent* e)override{if(e->button()!=Qt::LeftButton)return;animation.stop();setSliderDown(true);setSliderPosition(at(e->position().x()));}
 void mouseMoveEvent(QMouseEvent* e)override{
  const int tick=at(e->position().x());if(isSliderDown())setSliderPosition(tick);QString note;
  const double seconds=secondsForSlider(tick),duration=view().duration;
  if(duration>0)note=TimelineClockFormat::forSource(duration).text(seconds,true);
  QString state=cacheHint;
  if(duration>0&&!cacheRanges.isEmpty()){
   const bool retained=std::any_of(cacheRanges.begin(),cacheRanges.end(),[seconds](const auto& range){return std::isfinite(range.first)&&std::isfinite(range.second)&&range.first<=seconds&&seconds<=range.second;});
   if(staleRanges){if(state.isEmpty()||state==tr("RAM cache")||state==tr("RAM cache (mapped timeline)"))state=tr("Cache sample delayed");}
   else if(retained)state=estimatedRanges?tr("Mapped RAM cache (media timestamps)"):tr("Cached");
   else if(state.isEmpty()||state==tr("RAM cache")||state==tr("RAM cache (mapped timeline)"))state=estimatedRanges?tr("Outside mapped cache; location unknown"):tr("Outside shown cache");
  }
  if(!state.isEmpty())note+=(note.isEmpty()?QString():QString("\n"))+state;
  if(!staleRanges&&packetCache&&seconds>=currentPacket.first&&seconds<currentPacket.second)
   note+=QString("\n")+(packetCache==1?tr("Playback packet: source bytes retained"):tr("Playback packet: source bytes no longer retained"));

  if(hint)hint(this,e->globalPosition().toPoint(),note);
 }
 void mouseReleaseEvent(QMouseEvent* e)override{
  if(e->button()==Qt::LeftButton&&isSliderDown()){
   setSliderPosition(at(e->position().x()));my_ui_timeline_sample(model,secondsForSlider(sliderPosition()),0,1.,now());setSliderDown(false);update();
  }
 }
 void paintEvent(QPaintEvent*)override{
  QPainter p(this);
  const auto state=view();
  const bool down=isSliderDown();
  const smallthingz::myvid::TimelineVisualState visual{state.duration,down?secondsForSlider(sliderPosition()):state.position,
       previewing,underMouse(),down,estimatedRanges,staleRanges};
  smallthingz::myvid::paintTimeline(p,palette(),track(),height(),visual,cacheRanges);
 }
};
