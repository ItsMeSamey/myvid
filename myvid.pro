QT += widgets openglwidgets concurrent
CONFIG += c++17 release
CONFIG -= debug
TEMPLATE = app
TARGET = myvid
SOURCES += ui/main.cpp
LIBS += -L$$PWD/target/release -lmyvid -lmpv -ldl -lpthread -lm
PRE_TARGETDEPS += $$PWD/target/release/libmyvid.a
