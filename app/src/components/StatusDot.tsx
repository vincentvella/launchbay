import { View } from 'react-native';

import type { JobStatus } from '../api';
import { STATUS_DOT } from '../status';

export function StatusDot({ status }: { status: JobStatus }) {
  return <View accessibilityLabel={status} className={`size-2.5 rounded-full ${STATUS_DOT[status]}`} />;
}
