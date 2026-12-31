#pragma once
#include <QSize>
#include <QRect>
#include <QRegion>
#include <QtMath>
#include <cmath>
#include <array>
#include <optional>
#include <utility>

namespace compact_effects {
// Preserve actual fitted/raster aspect, including portrait. Full 4K
// landscape or portrait: <=3600 result texels, two 4-byte attachments
// (2x scene + result), <=72,000 nominal bytes. Crop before allocation.
inline constexpr quint64 budgetBytes=72000u;
inline constexpr quint64 embeddedBytes=2u*82u*4u*4u;
inline constexpr bool fitsBudget(quint64 compact,quint64 detector,quint64 art=0){
 return compact<=budgetBytes&&detector<=budgetBytes-compact&&art<=budgetBytes-compact-detector;
}
inline QSize grid(QSize source,QSize physicalFit,quint64 reserved=0){
 const double w=qMax(1,qMin(source.width(),physicalFit.width()));
 const double h=qMax(1,qMin(source.height(),physicalFit.height()));
 double scale=qMin(1.,qMin(3840./qMax(w,h),std::sqrt(8294400./(w*h))));
 int x=qMax(1,qCeil(w*scale/48.)),y=qMax(1,qCeil(h*scale/48.));
 const int limit=qMax(1,int((budgetBytes-qMin<quint64>(reserved,budgetBytes-20u))/20u));
 while(x*y>limit){if(x>=y)--x;else --y;}
 return QSize(x,y);
}
// Pixel coordinates are mapped to full-grid source cells, bottom-left,
// including fitted edge clamping. Pad the actual visible union, not
// arbitrary offscreen or gutter areas. The 10-tap scene kernel has ±9
// scene-cell support (4.5 result cells); 6 also covers bilinear sampling.
inline QRect covered(QRectF screen,QRectF fitted,QSize g,int pad){
 if(screen.isEmpty()||fitted.isEmpty())return {};
 const auto x=[&](qreal v){return qBound(0.,(v-fitted.left())/fitted.width(),1.)*g.width();};
 const auto y=[&](qreal v){return (1.-qBound(0.,(v-fitted.top())/fitted.height(),1.))*g.height();};
 int left=qFloor(x(screen.left()))-pad,right=qCeil(x(screen.right()))+pad;
 int bottom=qFloor(y(screen.bottom()))-pad,top=qCeil(y(screen.top()))+pad;
 return QRect(left,bottom,right-left,top-bottom).intersected(QRect(QPoint(),g));
}
// Coverage is independent of decoder frame identity. Retain only the last
// geometry, never frame pixels or an extra render target.
struct GeometryInput {
 QSize source,physicalFit;
 QRectF fitted;
 QSize viewport;
 std::array<QRect,4> popups;
 QRect tooltip,osd;
 int strip;
 bool embedded;
 bool operator==(const GeometryInput& other)const{
  // QRectF equality is fuzzy. Even a one-ULP move at a cell boundary
  // can affect floor/ceil, so compare each coordinate exactly.
  return fitted.x()==other.fitted.x()&&fitted.y()==other.fitted.y()&&
      fitted.width()==other.fitted.width()&&fitted.height()==other.fitted.height()&&
      source==other.source&&physicalFit==other.physicalFit&&viewport==other.viewport&&
      popups==other.popups&&tooltip==other.tooltip&&osd==other.osd&&
      strip==other.strip&&embedded==other.embedded;
 }
};
struct Geometry { QSize grid; QRegion coverage; QRect crop; };
class GeometryCache {
 std::optional<GeometryInput> previous;
 Geometry result;
public:
 void clear(){previous.reset();result={};}
 // QRegion is implicitly shared. Return a snapshot so a queued retry
 // survives storage retirement or a subsequent change of geometry.
 Geometry resolve(const GeometryInput& input){
  if(previous&&*previous==input)return result;
  Geometry next;
  next.grid=grid(input.source,input.physicalFit,input.embedded?embeddedBytes:0);
  const QRectF viewport(QPointF(),QSizeF(input.viewport));
  auto add=[&](QRectF screen){
   if(screen.isEmpty())return;
   const auto r=covered(screen.intersected(viewport),input.fitted,next.grid,6);
   if(!r.isEmpty())next.coverage+=r;
  };
  for(const auto& rect:input.popups)add(rect);
  add(input.tooltip);add(input.osd);
  if(input.strip)add(QRectF(0,input.viewport.height()-input.strip,input.viewport.width(),input.strip));
  next.crop=next.coverage.boundingRect();
  previous=input;
  result=std::move(next);
  return result;
 }
};
inline quint64 nominalBytes(QSize crop){return crop.isEmpty()?0:quint64(crop.width())*crop.height()*20u;}
}
