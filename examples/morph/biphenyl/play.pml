load "source.mol2", start_pose
load "target.mol2", end_pose

morph motion, start_pose, end_pose, steps=59
disable start_pose
disable end_pose
hide everything, motion
show sticks, motion

set_color frost, [44, 178, 178]
color frost, motion
set_color honey, [241, 150, 43]
color honey, motion and (name C7+C8+C9+C10+C11+C12)
set stick_radius, 0.13
show spheres, motion
set sphere_scale, 0.15
set valence, off
reset
turn x, -11
turn z, -18
zoom motion, buffer=0.1

set movie_fps, 24
mset 1 -61 60 -2
frame 1
mplay
