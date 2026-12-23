#pragma once
#include <QtWidgets>
#include <QPainterPath>
#include <functional>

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
 double duration=0;bool previewing=false;QString cacheHint;
public:
 std::function<void(QWidget*,QPoint,const QString&)> hint;
 explicit Timeline(QWidget* parent=nullptr):QSlider(Qt::Horizontal,parent){setRange(0,10000);setFixedHeight(20);setMouseTracking(true);setCursor(Qt::PointingHandCursor);setFocusPolicy(Qt::NoFocus);}
 void setDuration(double n){duration=n;}
 void setPreviewing(bool value){
  if(previewing==value)return;previewing=value;
  setAccessibleDescription(value?QString("Scrub preview; release to seek"):QString());update();
 }
 void setCacheHint(const QString& hint){if(cacheHint!=hint)cacheHint=hint;}
protected:
 int at(int x)const{return qBound(0,qRound((x-7.0)*maximum()/qMax(1,width()-14)),maximum());}
 void mousePressEvent(QMouseEvent* e)override{if(e->button()!=Qt::LeftButton)return;setSliderDown(true);setSliderPosition(at(e->position().x()));}
 void mouseMoveEvent(QMouseEvent* e)override{if(isSliderDown())setSliderPosition(at(e->position().x()));QString note;if(duration>0){int sec=int(duration*at(e->position().x())/maximum());note=QString("%1:%2").arg(sec/60).arg(sec%60,2,10,QChar('0'));}if(!cacheHint.isEmpty())note+=(note.isEmpty()?QString():QString("\n"))+cacheHint;if(hint)hint(this,e->globalPosition().toPoint(),note);}
 void mouseReleaseEvent(QMouseEvent* e)override{if(e->button()==Qt::LeftButton&&isSliderDown()){setSliderPosition(at(e->position().x()));setSliderDown(false);}}
 void paintEvent(QPaintEvent*)override{
  QPainter p(this);p.setRenderHint(QPainter::Antialiasing);p.setPen(Qt::NoPen);
  qreal w=width()-14,y=height()/2.0;auto x=[&](int n){return 7+w*n/maximum();};
  p.setBrush(palette().color(QPalette::Mid));p.drawRoundedRect(QRectF(7,y-2,w,4),2,2);
  p.setBrush(palette().color(QPalette::Highlight));p.drawRoundedRect(QRectF(7,y-2,x(sliderPosition())-7,4),2,2);
  const auto center=QPointF(x(sliderPosition()),y);
  if(previewing){
   p.setPen(QPen(palette().color(QPalette::Highlight),2));p.setBrush(palette().color(QPalette::Window));
   p.drawEllipse(center,5,5);
  }else{
   const auto radius=underMouse()||isSliderDown()?6:4;
   p.drawEllipse(center,radius,radius);
  }
 }
};
