#include <algorithm>
#pragma once
#include <QtWidgets>
#include <QPainterPath>
#include <functional>
#include <cmath>

inline void paintTransportHover(QPainter& p,const QWidget* widget,bool down,bool focused=false){
 if(widget->underMouse()||down){auto tint=widget->palette().color(QPalette::Highlight);tint.setAlpha(down?95:56);p.setPen(Qt::NoPen);p.setBrush(tint);p.drawRoundedRect(widget->rect().adjusted(1,1,-1,-1),6,6);}
 if(focused){p.setPen(QPen(widget->palette().color(QPalette::Mid),1));p.setBrush(Qt::NoBrush);p.drawRoundedRect(QRectF(widget->rect()).adjusted(1.5,1.5,-1.5,-1.5),6,6);}
}
class TransportTextButton final:public QPushButton {
public:
 explicit TransportTextButton(const QString& text,QWidget* parent=nullptr):QPushButton(text,parent){setFlat(true);setCursor(Qt::PointingHandCursor);setFocusPolicy(Qt::StrongFocus);setAutoDefault(false);}
protected:
 void paintEvent(QPaintEvent*)override{
  QPainter p(this);p.setRenderHint(QPainter::Antialiasing);paintTransportHover(p,this,isDown(),hasFocus());
  p.setPen(palette().color(isEnabled()?QPalette::Active:QPalette::Disabled,QPalette::WindowText));p.setFont(font());
  p.drawText(rect().adjusted(6,0,-6,0),Qt::AlignCenter|Qt::TextHideMnemonic,text());
 }
};

class IconButton final : public QAbstractButton {
 QString glyph;QIcon folderIcon;
 void refreshFolderIcon(){if(glyph=="open"){folderIcon=QIcon::fromTheme("folder-open");if(folderIcon.isNull())folderIcon=QIcon::fromTheme("document-open");}}
 static QPainterPath trianglePath(qreal x,bool right){
  QPainterPath path;path.moveTo(x,5);path.lineTo(x+(right?11:-11),12);path.lineTo(x,19);path.closeSubpath();return path;
 }
public:
 explicit IconButton(QString icon,QString tip,QWidget* parent=nullptr):QAbstractButton(parent),glyph(std::move(icon)){
  setToolTip(tip);setAccessibleName(tip);setCursor(Qt::PointingHandCursor);setFocusPolicy(Qt::NoFocus);setFixedSize(34,34);refreshFolderIcon();
 }
 void icon(const char* value){const QLatin1StringView text(value);if(glyph!=text){glyph=QString(text);update();}}
protected:
 void changeEvent(QEvent* e)override{QAbstractButton::changeEvent(e);if(e->type()==QEvent::PaletteChange||e->type()==QEvent::ThemeChange){refreshFolderIcon();update();}}
 void paintEvent(QPaintEvent*) override {
  QPainter p(this);p.setRenderHint(QPainter::Antialiasing);
  paintTransportHover(p,this,isDown(),hasFocus());
  if(glyph=="open"&&!folderIcon.isNull()){folderIcon.paint(&p,QRect((width()-24)/2,(height()-24)/2,24,24));return;}
  p.translate(width()/2.0-12,height()/2.0-12);p.setPen(QPen(palette().color(QPalette::ButtonText),1.7,Qt::SolidLine,Qt::RoundCap,Qt::RoundJoin));p.setBrush(Qt::NoBrush);
  auto line=[&](qreal a,qreal b,qreal c,qreal d){p.drawLine(QPointF(a,b),QPointF(c,d));};
  if(glyph=="play"){static const auto path=trianglePath(8,true);p.fillPath(path,palette().color(QPalette::ButtonText));}
  else if(glyph=="pause"){p.setBrush(palette().color(QPalette::ButtonText));p.setPen(Qt::NoPen);p.drawRoundedRect(QRectF(7,5,4,14),1,1);p.drawRoundedRect(QRectF(14,5,4,14),1,1);}
  else if(glyph=="prev"){static const auto path=trianglePath(18,false);p.fillPath(path,palette().color(QPalette::ButtonText));line(5,5,5,19);}
  else if(glyph=="next"){static const auto path=trianglePath(6,true);p.fillPath(path,palette().color(QPalette::ButtonText));line(19,5,19,19);}
  else if(glyph=="volume"||glyph=="mute"){static const auto path=[] {QPainterPath a;a.moveTo(4,9);a.lineTo(8,9);a.lineTo(12,5);a.lineTo(12,19);a.lineTo(8,15);a.lineTo(4,15);a.closeSubpath();return a;}();p.drawPath(path);if(glyph=="mute"){line(16,9,21,15);line(21,9,16,15);}else{p.drawArc(QRectF(9,7,10,10),-60*16,120*16);p.drawArc(QRectF(7,3,18,18),-60*16,120*16);}}
  else if(glyph=="queue"){for(int y:{6,12,18}){line(8,y,21,y);p.drawPoint(QPointF(4,y));}}
  else if(glyph=="sub"){p.drawRoundedRect(QRectF(3,5,18,14),2,2);line(6,11,10,11);line(13,11,18,11);line(6,15,13,15);line(16,15,18,15);}
  else if(glyph=="tune"){for(int y:{6,12,18})line(4,y,20,y);p.setBrush(palette().color(QPalette::Window));p.drawEllipse(QPointF(9,6),2,2);p.drawEllipse(QPointF(15,12),2,2);p.drawEllipse(QPointF(11,18),2,2);}
  else if(glyph=="restore"){for(int x:{10,14})for(int y:{10,14}){line(x,y,x+(x==10?-6:6),y);line(x,y,x,y+(y==10?-6:6));}}
  else if(glyph=="full"){for(int x:{4,20})for(int y:{4,20}){line(x,y,x+(x==4?6:-6),y);line(x,y,x,y+(y==4?6:-6));}}
  else if(glyph=="open"){static const auto path=[] {QPainterPath a;a.moveTo(3,18);a.lineTo(3,6);a.lineTo(10,6);a.lineTo(12,9);a.lineTo(21,9);a.lineTo(18,18);a.closeSubpath();return a;}();p.drawPath(path);}
  else if(glyph=="link"){p.drawRoundedRect(QRectF(3,7,12,7),3,3);p.drawRoundedRect(QRectF(9,10,12,7),3,3);line(9,12,15,12);}
  else if(glyph=="more"){p.setBrush(palette().color(QPalette::ButtonText));p.setPen(Qt::NoPen);for(int x:{5,12,19})p.drawEllipse(QPointF(x,12),1.7,1.7);}
 }
};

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
 QElapsedTimer clock;
 QTimer animation;
 QVector<QPair<double,double>> cacheRanges;
 uint64_t now()const{return uint64_t(clock.nsecsElapsed());}
 TimelineView view(bool animation=false)const{return my_ui_timeline_view(model,now(),animation?qMax(0,width()-14)*devicePixelRatioF():0.,!animation||!isVisible()||isSliderDown()||previewing);}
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
 void setCacheRanges(const QVector<QPair<double,double>>& ranges,bool estimated=false){if(cacheRanges==ranges&&estimatedRanges==estimated&&!staleRanges)return;cacheRanges=ranges;estimatedRanges=estimated;staleRanges=false;update();}
 void setCacheWindow(double first,double last,bool estimated=true,bool stale=false){
  if(!std::isfinite(first)||!std::isfinite(last)||last<=first){if(!cacheRanges.isEmpty()){cacheRanges.clear();update();}estimatedRanges=false;staleRanges=false;return;}
  if(estimatedRanges==estimated&&staleRanges==stale&&cacheRanges.size()==1&&cacheRanges.front()==QPair<double,double>(first,last))return;
  estimatedRanges=estimated;staleRanges=stale;cacheRanges.resize(1);cacheRanges[0]={first,last};update();
 }
 void setPreviewing(bool value){if(previewing==value)return;previewing=value;setAccessibleDescription(value?QString("Scrub preview; release to seek"):QString());refreshAnimation();update();}
 void setCacheHint(const QString& hint){if(cacheHint!=hint)cacheHint=hint;}
protected:
 int at(qreal x)const{return my_ui_timeline_slider(model,double((x-7.0)/qMax(1,width()-14)),1);}
 void showEvent(QShowEvent* e)override{QSlider::showEvent(e);refreshAnimation();}
 void hideEvent(QHideEvent* e)override{animation.stop();QSlider::hideEvent(e);}
 void resizeEvent(QResizeEvent* e)override{QSlider::resizeEvent(e);refreshAnimation();}
 void mousePressEvent(QMouseEvent* e)override{if(e->button()!=Qt::LeftButton)return;animation.stop();setSliderDown(true);setSliderPosition(at(e->position().x()));}
 void mouseMoveEvent(QMouseEvent* e)override{
  const int tick=at(e->position().x());if(isSliderDown())setSliderPosition(tick);QString note;
  const double seconds=secondsForSlider(tick),duration=view().duration;
  if(duration>0){const qint64 ms=qRound64(seconds*1000.0);note=ms>=3600000?QString("%1:%2:%3.%4").arg(ms/3600000).arg(ms/60000%60,2,10,QChar('0')).arg(ms/1000%60,2,10,QChar('0')).arg(ms%1000,3,10,QChar('0')):QString("%1:%2.%3").arg(ms/60000).arg(ms/1000%60,2,10,QChar('0')).arg(ms%1000,3,10,QChar('0'));}
  QString state=cacheHint;
  if(duration>0&&!cacheRanges.isEmpty()){
   const bool retained=std::any_of(cacheRanges.begin(),cacheRanges.end(),[seconds](const auto& range){return std::isfinite(range.first)&&std::isfinite(range.second)&&range.first<=seconds&&seconds<=range.second;});
   if(staleRanges){if(state.isEmpty()||state==tr("RAM cache")||state==tr("RAM cache (estimated timeline)"))state=tr("Cache sample delayed");}
   else if(retained)state=estimatedRanges?tr("Estimated cache region (byte-based)"):tr("Cached");
   else if(state.isEmpty()||state==tr("RAM cache")||state==tr("RAM cache (estimated timeline)"))state=estimatedRanges?tr("Outside estimated cache"):tr("Outside shown cache");
  }
  if(!state.isEmpty())note+=(note.isEmpty()?QString():QString("\n"))+state;
  if(hint)hint(this,e->globalPosition().toPoint(),note);
 }
 void mouseReleaseEvent(QMouseEvent* e)override{
  if(e->button()==Qt::LeftButton&&isSliderDown()){
   setSliderPosition(at(e->position().x()));my_ui_timeline_sample(model,secondsForSlider(sliderPosition()),0,1.,now());setSliderDown(false);update();
  }
 }
 void paintEvent(QPaintEvent*)override{
  QPainter p(this);p.setRenderHint(QPainter::Antialiasing);p.setPen(Qt::NoPen);
  const auto state=view();const auto duration=state.duration;
  const qreal w=qMax(1,width()-14),y=height()/2.0;auto x=[&](double seconds){return 7+w*(duration>0&&std::isfinite(seconds)?qBound(0.,seconds,duration)/duration:0.0);};
  p.setBrush(palette().color(QPalette::Mid));p.drawRoundedRect(QRectF(7,y-2,w,4),2,2);
  const auto center=QPointF(x(isSliderDown()?secondsForSlider(sliderPosition()):state.position),y);
  p.setBrush(palette().color(QPalette::Highlight));p.drawRoundedRect(QRectF(7,y-2,center.x()-7,4),2,2);
  auto retained=palette().color(QPalette::WindowText);retained.setAlpha(staleRanges?50:estimatedRanges?100:200);p.setBrush(retained);
  for(const auto& range:cacheRanges){if(!std::isfinite(range.first)||!std::isfinite(range.second)||range.second<=range.first)continue;const qreal a=x(range.first),b=x(range.second);if(b>a)p.drawRoundedRect(QRectF(a,y+3,b-a,3),1.5,1.5);}
  p.setBrush(palette().color(QPalette::Highlight));
  if(previewing){p.setPen(QPen(palette().color(QPalette::Highlight),2));p.setBrush(palette().color(QPalette::Window));p.drawEllipse(center,5,5);}
  else{const auto radius=underMouse()||isSliderDown()?6:4;p.drawEllipse(center,radius,radius);}
 }
};
