#include <algorithm>
#pragma once
#include <QtWidgets>
#include <QPainterPath>
#include <functional>
#include <cmath>

class IconButton final : public QAbstractButton {
 QString glyph;
public:
 explicit IconButton(QString icon,QString tip,QWidget* parent=nullptr):QAbstractButton(parent),glyph(std::move(icon)){
  setToolTip(tip);setAccessibleName(tip);setCursor(Qt::PointingHandCursor);setFocusPolicy(Qt::NoFocus);setFixedSize(34,34);
 }
 void icon(QString value){if(glyph!=value){glyph=std::move(value);update();}}
protected:
 void paintEvent(QPaintEvent*) override {
  QPainter p(this);p.setRenderHint(QPainter::Antialiasing);
  if(underMouse()||isDown()){p.setPen(Qt::NoPen);p.setBrush(palette().color(isDown()?QPalette::Mid:QPalette::Midlight));p.drawRoundedRect(rect().adjusted(1,1,-1,-1),8,8);}
  p.translate(width()/2.0-12,height()/2.0-12);p.setPen(QPen(palette().color(QPalette::ButtonText),1.7,Qt::SolidLine,Qt::RoundCap,Qt::RoundJoin));p.setBrush(Qt::NoBrush);
  auto line=[&](qreal a,qreal b,qreal c,qreal d){p.drawLine(QPointF(a,b),QPointF(c,d));};
  auto triangle=[&](qreal x,bool right){QPainterPath path;path.moveTo(x,5);path.lineTo(x+(right?11:-11),12);path.lineTo(x,19);path.closeSubpath();p.fillPath(path,palette().color(QPalette::ButtonText));};
  if(glyph=="play"){triangle(8,true);}
  else if(glyph=="pause"){p.setBrush(palette().color(QPalette::ButtonText));p.setPen(Qt::NoPen);p.drawRoundedRect(QRectF(7,5,4,14),1,1);p.drawRoundedRect(QRectF(14,5,4,14),1,1);}
  else if(glyph=="prev"){triangle(18,false);line(5,5,5,19);}
  else if(glyph=="next"){triangle(6,true);line(19,5,19,19);}
  else if(glyph=="volume"||glyph=="mute"){QPainterPath a;a.moveTo(4,9);a.lineTo(8,9);a.lineTo(12,5);a.lineTo(12,19);a.lineTo(8,15);a.lineTo(4,15);a.closeSubpath();p.drawPath(a);if(glyph=="mute"){line(16,9,21,15);line(21,9,16,15);}else{p.drawArc(QRectF(9,7,10,10),-60*16,120*16);p.drawArc(QRectF(7,3,18,18),-60*16,120*16);}}
  else if(glyph=="queue"){for(int y:{6,12,18}){line(8,y,21,y);p.drawPoint(QPointF(4,y));}}
  else if(glyph=="sub"){p.drawRoundedRect(QRectF(3,5,18,14),2,2);line(6,11,10,11);line(13,11,18,11);line(6,15,13,15);line(16,15,18,15);}
  else if(glyph=="tune"){for(int y:{6,12,18})line(4,y,20,y);p.setBrush(palette().color(QPalette::Window));p.drawEllipse(QPointF(9,6),2,2);p.drawEllipse(QPointF(15,12),2,2);p.drawEllipse(QPointF(11,18),2,2);}
  else if(glyph=="restore"){for(int x:{10,14})for(int y:{10,14}){line(x,y,x+(x==10?-6:6),y);line(x,y,x,y+(y==10?-6:6));}}
  else if(glyph=="full"){for(int x:{4,20})for(int y:{4,20}){line(x,y,x+(x==4?6:-6),y);line(x,y,x,y+(y==4?6:-6));}}
  else if(glyph=="open"){QPainterPath a;a.moveTo(3,18);a.lineTo(3,6);a.lineTo(10,6);a.lineTo(12,9);a.lineTo(21,9);a.lineTo(18,18);a.closeSubpath();p.drawPath(a);}
  else if(glyph=="link"){p.drawRoundedRect(QRectF(3,7,12,7),3,3);p.drawRoundedRect(QRectF(9,10,12,7),3,3);line(9,12,15,12);}
  else if(glyph=="more"){p.setBrush(palette().color(QPalette::ButtonText));p.setPen(Qt::NoPen);for(int x:{5,12,19})p.drawEllipse(QPointF(x,12),1.7,1.7);}
 }
};

class Timeline final : public QSlider {
 static constexpr int fineRange=1000000000;
 static constexpr double horizon=0.25;
 double duration=0,frameRate=0,frameTimeBase=0,anchor=0,rate=1;
 bool running=false,previewing=false,estimatedRanges=false;
 QString cacheHint;
 QElapsedTimer sampleAge;
 QTimer animation;
 QVector<QPair<double,double>> cacheRanges;
 double bounded(double seconds)const{return std::isfinite(seconds)?qBound(0.0,seconds,duration):0.0;}
 double positionNow()const{
  if(!running||!sampleAge.isValid())return bounded(anchor);
  return bounded(anchor+rate*qMin(horizon,double(sampleAge.nsecsElapsed())/1e9));
 }
 double snap(double seconds)const{
  if(frameRate<=0||duration<=0)return bounded(seconds);
  const double last=qMax(0.0,std::ceil(duration*frameRate)-1.0);
  return bounded(qMin(std::round(bounded(seconds)*frameRate),last)/frameRate);
 }
 void refreshAnimation(){
  const double pixelsPerMs=duration>0?qMax(0,width()-14)*rate*devicePixelRatioF()/(1000.0*duration):0.0;
  if(!running||!isVisible()||isSliderDown()||previewing||!sampleAge.isValid()||sampleAge.nsecsElapsed()>=250000000||positionNow()>=duration||pixelsPerMs*250.0<0.25){animation.stop();return;}
  const int interval=qBound(16,int(std::ceil(qMin(100.0,0.25/pixelsPerMs))),100);
  if(!animation.isActive()||animation.interval()!=interval)animation.start(interval);
 }
public:
 std::function<void(QWidget*,QPoint,const QString&)> hint;
 explicit Timeline(QWidget* parent=nullptr):QSlider(Qt::Horizontal,parent){
  setRange(0,fineRange);setFixedHeight(20);setMouseTracking(true);setCursor(Qt::PointingHandCursor);setFocusPolicy(Qt::NoFocus);
  animation.setTimerType(Qt::PreciseTimer);connect(&animation,&QTimer::timeout,this,[this]{update();refreshAnimation();});
 }
 void setDuration(double n){n=std::isfinite(n)?qMax(0.0,n):0.0;if(duration==n)return;duration=n;anchor=bounded(anchor);if(duration<=0){running=false;sampleAge.invalidate();}refreshAnimation();update();}
 void setFrameRate(double n,double timeBase=0){frameRate=std::isfinite(n)&&n>0&&n<=1000?n:0;frameTimeBase=std::isfinite(timeBase)&&timeBase>0?timeBase:0;setSingleStep(qBound(1,qRound(qMin(double(fineRange),frameRate>0&&duration>0?fineRange/(duration*frameRate):fineRange/qMax(1.0,duration))),fineRange));}
 int sliderForSeconds(double seconds)const{return duration>0?qBound(0,qRound(bounded(seconds)*fineRange/duration),fineRange):0;}
 double secondsForSlider(int n)const{return snap(duration*qBound(0,n,fineRange)/double(fineRange));}
 // The demuxer's actual timestamps may be quantized to milliseconds. Seek
 // just below the intended frame, never so far as to select its predecessor.
 double seekSecondsForSlider(int n)const{const double s=secondsForSlider(n);return frameRate>0?qMax(0.0,s-qMin(0.25/frameRate,frameTimeBase+0.000001)):s;}
 double displayedSeconds()const{return isSliderDown()?secondsForSlider(sliderPosition()):positionNow();}
 void setPositionSeconds(double seconds){
  seconds=bounded(seconds);const bool changed=running||anchor!=seconds||(!isSliderDown()&&sliderPosition()!=sliderForSeconds(seconds));running=false;sampleAge.invalidate();animation.stop();anchor=seconds;
  if(!isSliderDown()){QSignalBlocker block(this);setSliderPosition(sliderForSeconds(anchor));}
  if(changed)update();
 }
 void setPlaybackSample(double seconds,bool playing,double speed=1){
  seconds=bounded(seconds);playing=playing&&duration>0&&std::isfinite(speed)&&speed>0;
  if(!playing){if(running||anchor!=seconds||sliderPosition()!=sliderForSeconds(seconds))setPositionSeconds(seconds);return;}
  if(!running||anchor!=seconds||rate!=speed||!sampleAge.isValid()){anchor=seconds;rate=speed;running=true;sampleAge.start();if(!isSliderDown()){QSignalBlocker block(this);setSliderPosition(sliderForSeconds(seconds));}update();}
  refreshAnimation();
 }
 void setCacheRanges(const QVector<QPair<double,double>>& ranges,bool estimated=false){if(cacheRanges==ranges&&estimatedRanges==estimated)return;cacheRanges=ranges;estimatedRanges=estimated;update();}
 void setCacheWindow(double first,double last){
  if(!std::isfinite(first)||!std::isfinite(last)||last<=first){if(!cacheRanges.isEmpty()){cacheRanges.clear();update();}estimatedRanges=false;return;}
  if(estimatedRanges&&cacheRanges.size()==1&&cacheRanges.front()==QPair<double,double>(first,last))return;
  estimatedRanges=true;cacheRanges.resize(1);cacheRanges[0]={first,last};update();
 }
 void setPreviewing(bool value){if(previewing==value)return;previewing=value;setAccessibleDescription(value?QString("Scrub preview; release to seek"):QString());refreshAnimation();update();}
 void setCacheHint(const QString& hint){if(cacheHint!=hint)cacheHint=hint;}
protected:
 int at(qreal x)const{return sliderForSeconds(snap(duration*qBound(0.0,double((x-7.0)/qMax(1,width()-14)),1.0)));}
 void showEvent(QShowEvent* e)override{QSlider::showEvent(e);refreshAnimation();}
 void hideEvent(QHideEvent* e)override{animation.stop();QSlider::hideEvent(e);}
 void resizeEvent(QResizeEvent* e)override{QSlider::resizeEvent(e);refreshAnimation();}
 void mousePressEvent(QMouseEvent* e)override{if(e->button()!=Qt::LeftButton)return;animation.stop();setSliderDown(true);setSliderPosition(at(e->position().x()));}
 void mouseMoveEvent(QMouseEvent* e)override{
  const int tick=at(e->position().x());if(isSliderDown())setSliderPosition(tick);QString note;
  const double seconds=secondsForSlider(tick);
  if(duration>0){const qint64 ms=qRound64(seconds*1000.0);note=ms>=3600000?QString("%1:%2:%3.%4").arg(ms/3600000).arg(ms/60000%60,2,10,QChar('0')).arg(ms/1000%60,2,10,QChar('0')).arg(ms%1000,3,10,QChar('0')):QString("%1:%2.%3").arg(ms/60000).arg(ms/1000%60,2,10,QChar('0')).arg(ms%1000,3,10,QChar('0'));}
  QString state=cacheHint;
  if(duration>0&&!cacheRanges.isEmpty()){
   const bool retained=std::any_of(cacheRanges.begin(),cacheRanges.end(),[seconds](const auto& range){return std::isfinite(range.first)&&std::isfinite(range.second)&&range.first<=seconds&&seconds<=range.second;});
   if(retained)state=estimatedRanges?tr("Likely cached"):tr("Cached");
   else if(state.isEmpty()||state==tr("RAM cache"))state=tr("Outside shown cache");
  }
  if(!state.isEmpty())note+=(note.isEmpty()?QString():QString("\n"))+state;
  if(hint)hint(this,e->globalPosition().toPoint(),note);
 }
 void mouseReleaseEvent(QMouseEvent* e)override{
  if(e->button()==Qt::LeftButton&&isSliderDown()){
   setSliderPosition(at(e->position().x()));anchor=secondsForSlider(sliderPosition());running=false;sampleAge.invalidate();setSliderDown(false);update();
  }
 }
 void paintEvent(QPaintEvent*)override{
  QPainter p(this);p.setRenderHint(QPainter::Antialiasing);p.setPen(Qt::NoPen);
  const qreal w=qMax(1,width()-14),y=height()/2.0;auto x=[&](double seconds){return 7+w*(duration>0?bounded(seconds)/duration:0.0);};
  p.setBrush(palette().color(QPalette::Mid));p.drawRoundedRect(QRectF(7,y-2,w,4),2,2);
  const auto center=QPointF(x(displayedSeconds()),y);
  p.setBrush(palette().color(QPalette::Highlight));p.drawRoundedRect(QRectF(7,y-2,center.x()-7,4),2,2);
  auto retained=palette().color(QPalette::WindowText);retained.setAlpha(estimatedRanges?100:200);p.setBrush(retained);
  for(const auto& range:cacheRanges){if(!std::isfinite(range.first)||!std::isfinite(range.second)||range.second<=range.first)continue;const qreal a=x(range.first),b=x(range.second);if(b>a)p.drawRoundedRect(QRectF(a,y+3,b-a,3),1.5,1.5);}
  p.setBrush(palette().color(QPalette::Highlight));
  if(previewing){p.setPen(QPen(palette().color(QPalette::Highlight),2));p.setBrush(palette().color(QPalette::Window));p.drawEllipse(center,5,5);}
  else{const auto radius=underMouse()||isSliderDown()?6:4;p.drawEllipse(center,radius,radius);}
 }
};
