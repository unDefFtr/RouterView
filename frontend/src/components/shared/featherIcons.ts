// Feather's published entry is a webpack UMD bundle containing every icon,
// classnames, and core-js. Importing the SVG assets directly keeps only the
// icons RouterView renders in the bundle. Add an import and a map entry when
// a new icon name is used.
import activity from 'feather-icons/dist/icons/activity.svg?raw';
import alertCircle from 'feather-icons/dist/icons/alert-circle.svg?raw';
import alertTriangle from 'feather-icons/dist/icons/alert-triangle.svg?raw';
import archive from 'feather-icons/dist/icons/archive.svg?raw';
import arrowLeft from 'feather-icons/dist/icons/arrow-left.svg?raw';
import barChart2 from 'feather-icons/dist/icons/bar-chart-2.svg?raw';
import camera from 'feather-icons/dist/icons/camera.svg?raw';
import checkCircle from 'feather-icons/dist/icons/check-circle.svg?raw';
import chevronDown from 'feather-icons/dist/icons/chevron-down.svg?raw';
import chevronUp from 'feather-icons/dist/icons/chevron-up.svg?raw';
import clock from 'feather-icons/dist/icons/clock.svg?raw';
import copy from 'feather-icons/dist/icons/copy.svg?raw';
import cpu from 'feather-icons/dist/icons/cpu.svg?raw';
import download from 'feather-icons/dist/icons/download.svg?raw';
import edit2 from 'feather-icons/dist/icons/edit-2.svg?raw';
import eye from 'feather-icons/dist/icons/eye.svg?raw';
import eyeOff from 'feather-icons/dist/icons/eye-off.svg?raw';
import globe from 'feather-icons/dist/icons/globe.svg?raw';
import grid from 'feather-icons/dist/icons/grid.svg?raw';
import hardDrive from 'feather-icons/dist/icons/hard-drive.svg?raw';
import helpCircle from 'feather-icons/dist/icons/help-circle.svg?raw';
import info from 'feather-icons/dist/icons/info.svg?raw';
import layers from 'feather-icons/dist/icons/layers.svg?raw';
import link from 'feather-icons/dist/icons/link.svg?raw';
import list from 'feather-icons/dist/icons/list.svg?raw';
import lock from 'feather-icons/dist/icons/lock.svg?raw';
import logIn from 'feather-icons/dist/icons/log-in.svg?raw';
import logOut from 'feather-icons/dist/icons/log-out.svg?raw';
import monitor from 'feather-icons/dist/icons/monitor.svg?raw';
import moon from 'feather-icons/dist/icons/moon.svg?raw';
import plus from 'feather-icons/dist/icons/plus.svg?raw';
import printer from 'feather-icons/dist/icons/printer.svg?raw';
import refreshCw from 'feather-icons/dist/icons/refresh-cw.svg?raw';
import search from 'feather-icons/dist/icons/search.svg?raw';
import server from 'feather-icons/dist/icons/server.svg?raw';
import settings from 'feather-icons/dist/icons/settings.svg?raw';
import shield from 'feather-icons/dist/icons/shield.svg?raw';
import sliders from 'feather-icons/dist/icons/sliders.svg?raw';
import smartphone from 'feather-icons/dist/icons/smartphone.svg?raw';
import sun from 'feather-icons/dist/icons/sun.svg?raw';
import tablet from 'feather-icons/dist/icons/tablet.svg?raw';
import trash2 from 'feather-icons/dist/icons/trash-2.svg?raw';
import tv from 'feather-icons/dist/icons/tv.svg?raw';
import upload from 'feather-icons/dist/icons/upload.svg?raw';
import userPlus from 'feather-icons/dist/icons/user-plus.svg?raw';
import wifi from 'feather-icons/dist/icons/wifi.svg?raw';
import xCircle from 'feather-icons/dist/icons/x-circle.svg?raw';
import zap from 'feather-icons/dist/icons/zap.svg?raw';

export const featherIcons: Readonly<Record<string, string>> = {
  activity,
  'alert-circle': alertCircle,
  'alert-triangle': alertTriangle,
  archive,
  'arrow-left': arrowLeft,
  'bar-chart-2': barChart2,
  camera,
  'check-circle': checkCircle,
  'chevron-down': chevronDown,
  'chevron-up': chevronUp,
  clock,
  copy,
  cpu,
  download,
  'edit-2': edit2,
  eye,
  'eye-off': eyeOff,
  globe,
  grid,
  'hard-drive': hardDrive,
  'help-circle': helpCircle,
  info,
  layers,
  link,
  list,
  lock,
  'log-in': logIn,
  'log-out': logOut,
  monitor,
  moon,
  plus,
  printer,
  'refresh-cw': refreshCw,
  search,
  server,
  settings,
  shield,
  sliders,
  smartphone,
  sun,
  tablet,
  'trash-2': trash2,
  tv,
  upload,
  'user-plus': userPlus,
  wifi,
  'x-circle': xCircle,
  zap,
};
