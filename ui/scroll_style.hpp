#pragma once
#include <QtWidgets>

// Keep Qt's native scroll bar input/drag handling, replacing only the
// scrollbar's geometry and paint. All colors come from the live widget palette.
class ThinScrollStyle final:public QProxyStyle {
 struct Parts { QRect rail,thumb,before,after; };
 static Parts parts(const QStyleOptionSlider& s,int minimum){
  const bool horizontal=s.orientation==Qt::Horizontal;
  const int length=horizontal?s.rect.width():s.rect.height();
  const qint64 range=qMax<qint64>(0,qint64(s.maximum)-s.minimum),page=qMax(0,s.pageStep);
  const int thumb=range==0?length:qBound(qMin(length,minimum),int(qint64(length)*page/(range+page)),length);
  const int offset=QStyle::sliderPositionFromValue(s.minimum,s.maximum,s.sliderPosition,qMax(0,length-thumb),s.upsideDown);
  auto rect=[&](int from,int count){return horizontal?QRect(s.rect.x()+from,s.rect.y(),count,s.rect.height()):QRect(s.rect.x(),s.rect.y()+from,s.rect.width(),count);};
  return {s.rect,rect(offset,thumb),rect(0,offset),rect(offset+thumb,qMax(0,length-offset-thumb))};
 }
public:
 explicit ThinScrollStyle(QStyle* base):QProxyStyle(base){}
 int pixelMetric(PixelMetric metric,const QStyleOption* option=nullptr,const QWidget* widget=nullptr)const override{
  if(metric==PM_ScrollBarExtent)return 6; // logical pixels; device scale stays native
  if(metric==PM_ScrollBarSliderMin)return 20;
  return QProxyStyle::pixelMetric(metric,option,widget);
 }
 QRect subControlRect(ComplexControl control,const QStyleOptionComplex* option,SubControl sub,const QWidget* widget=nullptr)const override{
  const auto* s=qstyleoption_cast<const QStyleOptionSlider*>(option);
  if(control!=CC_ScrollBar||!s)return QProxyStyle::subControlRect(control,option,sub,widget);
  const auto p=parts(*s,pixelMetric(PM_ScrollBarSliderMin,s,widget));
  switch(sub){
   case SC_ScrollBarSlider:return p.thumb;
   case SC_ScrollBarGroove:return p.rail;
   case SC_ScrollBarSubPage:return s->upsideDown?p.after:p.before;
   case SC_ScrollBarAddPage:return s->upsideDown?p.before:p.after;
   default:return {}; // no invisible line arrows or dead hit areas
  }
 }
 SubControl hitTestComplexControl(ComplexControl control,const QStyleOptionComplex* option,const QPoint& pos,const QWidget* widget=nullptr)const override{
  if(control!=CC_ScrollBar||!qstyleoption_cast<const QStyleOptionSlider*>(option))return QProxyStyle::hitTestComplexControl(control,option,pos,widget);
  for(auto sub:{SC_ScrollBarSlider,SC_ScrollBarSubPage,SC_ScrollBarAddPage})
   if(subControlRect(control,option,sub,widget).contains(pos))return sub;
  return SC_None;
 }
 void drawComplexControl(ComplexControl control,const QStyleOptionComplex* option,QPainter* painter,const QWidget* widget=nullptr)const override{
  const auto* s=qstyleoption_cast<const QStyleOptionSlider*>(option);
  if(control!=CC_ScrollBar||!s){QProxyStyle::drawComplexControl(control,option,painter,widget);return;}
  const auto p=parts(*s,pixelMetric(PM_ScrollBarSliderMin,s,widget));
  if(p.rail.isEmpty()||p.thumb.isEmpty())return;
  const bool horizontal=s->orientation==Qt::Horizontal,enabled=s->state.testFlag(State_Enabled);
  const bool active=s->activeSubControls.testFlag(SC_ScrollBarSlider)&&(s->state&(State_MouseOver|State_Sunken));
  auto base=s->palette.color(enabled?QPalette::Active:QPalette::Disabled,QPalette::WindowText);
  auto rail=base;rail.setAlpha(enabled?18:9);
  auto near=base,far=base;near.setAlpha(enabled?(active?205:155):75);far.setAlpha(enabled?(active?155:105):48);
  auto thumb=horizontal?p.thumb.adjusted(0,1,0,-1):p.thumb.adjusted(1,0,-1,0);
  if(thumb.isEmpty())thumb=p.thumb;
  QLinearGradient gloss(thumb.topLeft(),horizontal?thumb.bottomLeft():thumb.topRight());
  gloss.setColorAt(0,near);gloss.setColorAt(1,far);
  painter->save();painter->setClipRect(p.rail);painter->fillRect(p.rail,rail);painter->fillRect(thumb,gloss);painter->restore();
 }
};
inline void installThinScrollStyle(QApplication& app){
 // Preserve the platform-selected style; do not force a Breeze or other theme.
 if(auto* base=QStyleFactory::create(app.style()->objectName()))app.setStyle(new ThinScrollStyle(base));
}
