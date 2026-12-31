#pragma once
#include <QOpenGLShaderProgram>

// Locations belong to one linked GL program. Cache even inactive uniforms
// (-1) and rebuild on relink. Never share locations across render passes,
// effect retries, or context replacement. Values still follow every draw.
class VideoProgram final : public QOpenGLShaderProgram {
public:
 struct Locations {
  GLint embeddedEnabled,embeddedPreviousValid,embeddedReproject,embeddedSuppress;
  GLint externalEdgeAxis,videoRect,targetPixels,framePixels;
  GLint edgeHistoryAlpha,edgeHistoryFastAlpha,edgeHistoryLevels,yuvMatrix;
  GLint yuvOffset,yuvScale,pixelLayout,sourceTenBit;
  GLint compactMode,compactPacked,compactOverlay,compactGrid;
  GLint compactOrigin,compactSize,prefilterPixels,backdropTexel;
  GLint historyAlpha,externalEdgeReady,subtitleVisible,subtitleRect;
  GLint overlayRect,nestedOverlay1,nestedOverlay2,nestedOverlay3;
  GLint popupCount,tooltipRect,osdRect,stripRect;
  GLint overlayRadiusPx,outputQuantization,ambientHistoryMissing,ambientStrength;
  GLint overlayStrength;
 } u{};
 bool link() override {
  if(!QOpenGLShaderProgram::link())return false;
#define MYVID_LOC(name) u.name=uniformLocation(#name)
  MYVID_LOC(embeddedEnabled);MYVID_LOC(embeddedPreviousValid);MYVID_LOC(embeddedReproject);
  MYVID_LOC(embeddedSuppress);MYVID_LOC(externalEdgeAxis);MYVID_LOC(videoRect);
  MYVID_LOC(targetPixels);MYVID_LOC(framePixels);MYVID_LOC(edgeHistoryAlpha);
  MYVID_LOC(edgeHistoryFastAlpha);MYVID_LOC(edgeHistoryLevels);MYVID_LOC(yuvMatrix);
  MYVID_LOC(yuvOffset);MYVID_LOC(yuvScale);MYVID_LOC(pixelLayout);
  MYVID_LOC(sourceTenBit);MYVID_LOC(compactMode);MYVID_LOC(compactPacked);
  MYVID_LOC(compactOverlay);MYVID_LOC(compactGrid);MYVID_LOC(compactOrigin);
  MYVID_LOC(compactSize);MYVID_LOC(prefilterPixels);MYVID_LOC(backdropTexel);
  MYVID_LOC(historyAlpha);MYVID_LOC(externalEdgeReady);MYVID_LOC(subtitleVisible);
  MYVID_LOC(subtitleRect);MYVID_LOC(overlayRect);MYVID_LOC(nestedOverlay1);
  MYVID_LOC(nestedOverlay2);MYVID_LOC(nestedOverlay3);MYVID_LOC(popupCount);
  MYVID_LOC(tooltipRect);MYVID_LOC(osdRect);MYVID_LOC(stripRect);
  MYVID_LOC(overlayRadiusPx);MYVID_LOC(outputQuantization);MYVID_LOC(ambientHistoryMissing);
  MYVID_LOC(ambientStrength);MYVID_LOC(overlayStrength);
#undef MYVID_LOC
  return true;
 }
};
