#pragma once
#include <QSize>
#include <QRect>
#include <QRegion>
#include <QtMath>
#include <cmath>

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
inline quint64 nominalBytes(QSize crop){return crop.isEmpty()?0:quint64(crop.width())*crop.height()*20u;}
}
